//! The slot `agent_browser`: one Chromium kept open for the agent while a prompt runs, its
//! screen recorded frame by frame, and Playwright's browser tool to drive it.
//!
//! With `chromium`, the main process starts Chromium before the first work order: headless, at
//! 1280×800, its remote debugging port on 127.0.0.1, its profile in a temporary directory outside
//! the data directory. It stays open until the prompt ends, so every work order finds the pages,
//! cookies, and state the last one left. The main process attaches to it over the debugging
//! protocol and starts a screencast of every page. Each frame becomes one `browser_frame`
//! record and is acknowledged at once; none is dropped. Each page opened, navigated, or closed
//! becomes one `browser_page` record.
//!
//! For each work order the main process serves the tool server `browser` on a socket in the
//! data directory, reached through `tools --socket` like the knowledge tools. For each
//! connection it runs the installed `playwright-mcp --cdp-endpoint <the browser's address>` as a
//! child over stdio and passes every line both ways. Each tool call is one row of `tool_calls`,
//! with its `store_write` record, written when its reply comes back and before the reply goes on.
//! The agent sees Playwright's own tools, with their own names and descriptions.
//!
//! `null_form` starts nothing, and the agent gets no browser tool.

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

use crate::events::{BrowserFrame, BrowserPage, Event};
use crate::knowledge::{Connection, ToolServer, WorkContext};
use crate::process;
use crate::steps::Ids;
use crate::store::{AGENT, Station, Store};
use crate::telemetry::Recorder;
use crate::values::now;

/// The name of the tool server, as the agent tool lists it.
pub const SERVER_NAME: &str = "browser";
/// The socket, in the data directory.
pub const SOCKET_FILE: &str = "browser.sock";
/// The browser and Playwright's browser tool, as the image installs them on the path.
pub const CHROMIUM: &str = "chromium";
pub const PLAYWRIGHT_MCP: &str = "playwright-mcp";
/// The size of the browser's window, and the largest frame of the screencast.
pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 800;
/// The JPEG quality of a frame.
pub const QUALITY: u32 = 60;
/// How long Chromium has to open its debugging port.
const START_LIMIT: Duration = Duration::from_secs(30);
/// How often the screencast's thread looks for the stop while no message comes.
const WAKE: Duration = Duration::from_millis(200);
/// How long Chromium has to end after the stop, before it is killed.
const GRACE: Duration = Duration::from_secs(5);

/// The slot `agent_browser`. It is not a step; it shapes the inner loop.
pub trait AgentBrowser: Send + Sync {
    /// Start the browser for one prompt. `null_form` starts nothing.
    fn open(&self) -> io::Result<()>;
    /// Serve the browser tool for one work order, or None when the agent gets none.
    fn serve(&self, context: WorkContext) -> io::Result<Option<ToolServer<BrowserTool>>>;
    /// Stop the browser and its screencast at the end of the prompt. Nothing is recorded after.
    fn close(&self);
}

/// `null_form`: no browser starts, and the agent gets no browser tool.
pub struct NoBrowser;

impl AgentBrowser for NoBrowser {
    fn open(&self) -> io::Result<()> {
        Ok(())
    }

    fn serve(&self, _context: WorkContext) -> io::Result<Option<ToolServer<BrowserTool>>> {
        Ok(None)
    }

    fn close(&self) {}
}

/// `chromium`: one Chromium for the prompt, recorded frame by frame, and Playwright's browser
/// tool for each work order.
pub struct ChromiumBrowser {
    recorder: Arc<Recorder>,
    store: Arc<Store>,
    ids: Arc<Ids>,
    /// The socket of the tool server, in the data directory.
    socket: PathBuf,
    /// This binary, whose `tools` command reaches the socket.
    executable: PathBuf,
    /// Where `playwright-mcp` runs: the agent's workspace, the root of the files it may use.
    workspace: PathBuf,
    running: Mutex<Option<Chromium>>,
}

impl ChromiumBrowser {
    pub fn new(
        recorder: Arc<Recorder>,
        store: Arc<Store>,
        ids: Arc<Ids>,
        socket: PathBuf,
        executable: PathBuf,
        workspace: PathBuf,
    ) -> Self {
        ChromiumBrowser {
            recorder,
            store,
            ids,
            socket,
            executable,
            workspace,
            running: Mutex::new(None),
        }
    }
}

impl AgentBrowser for ChromiumBrowser {
    fn open(&self) -> io::Result<()> {
        let mut running = self.running.lock().unwrap();
        if running.is_none() {
            *running = Some(Chromium::start(self.recorder.clone())?);
        }
        Ok(())
    }

    fn serve(&self, context: WorkContext) -> io::Result<Option<ToolServer<BrowserTool>>> {
        let endpoint = match self.running.lock().unwrap().as_ref() {
            Some(chromium) => chromium.endpoint.clone(),
            None => return Err(io::Error::other("the browser is not open")),
        };
        let tool = BrowserTool {
            store: self.store.clone(),
            ids: self.ids.clone(),
            context,
            endpoint,
            workspace: self.workspace.clone(),
        };
        ToolServer::start(&self.socket, &self.executable, tool).map(Some)
    }

    fn close(&self) {
        if let Some(chromium) = self.running.lock().unwrap().take() {
            chromium.stop();
        }
    }
}

/// One running Chromium: its process, its profile, its address, and its screencast.
struct Chromium {
    child: Child,
    _profile: tempfile::TempDir,
    /// The address of the debugging protocol: `http://127.0.0.1:<port>`.
    endpoint: String,
    screencast: Screencast,
}

impl Chromium {
    fn start(recorder: Arc<Recorder>) -> io::Result<Chromium> {
        let profile = tempfile::Builder::new().prefix("browser-").tempdir()?;
        let mut command = process::command(CHROMIUM);
        command
            .args([
                "--headless",
                "--remote-debugging-address=127.0.0.1",
                "--remote-debugging-port=0",
                &format!("--window-size={WIDTH},{HEIGHT}"),
                "--no-first-run",
                "--no-default-browser-check",
                "--no-sandbox",
                "--disable-dev-shm-usage",
            ])
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .arg("about:blank")
            .stderr(Stdio::null())
            .process_group(0);
        let mut child = command
            .spawn()
            .map_err(|e| io::Error::other(format!("{CHROMIUM}: {e}")))?;
        let (port, path) = match debugging_port(profile.path(), &mut child) {
            Ok(found) => found,
            Err(error) => {
                end_group(&mut child);
                return Err(error);
            }
        };
        let screencast = match Screencast::start(port, &path, recorder) {
            Ok(screencast) => screencast,
            Err(error) => {
                end_group(&mut child);
                return Err(error);
            }
        };
        Ok(Chromium {
            child,
            _profile: profile,
            endpoint: format!("http://127.0.0.1:{port}"),
            screencast,
        })
    }

    fn stop(mut self) {
        self.screencast.stop();
        end_group(&mut self.child);
    }
}

/// The port and the path of the debugging protocol, from the file `DevToolsActivePort` that
/// Chromium writes into its profile once the port is open.
fn debugging_port(profile: &Path, child: &mut Child) -> io::Result<(u16, String)> {
    let file = profile.join("DevToolsActivePort");
    let deadline = Instant::now() + START_LIMIT;
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(&file) {
            let mut lines = text.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next())
                && let Ok(port) = port.trim().parse::<u16>()
            {
                return Ok((port, path.trim().to_string()));
            }
        }
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "{CHROMIUM} ended ({status}) before its debugging port opened"
            )));
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(io::Error::other(format!(
        "{CHROMIUM} opened no debugging port within {}s",
        START_LIMIT.as_secs()
    )))
}

/// End a child and every process of its group: SIGTERM, then SIGKILL after the grace.
fn end_group(child: &mut Child) {
    let group = -(child.id() as i32);
    unsafe {
        libc::kill(group, libc::SIGTERM);
    }
    let deadline = Instant::now() + GRACE;
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    unsafe {
        libc::kill(group, libc::SIGKILL);
    }
    let _ = child.wait();
}

/// The screencast: one connection to the browser's debugging protocol, read by one thread.
struct Screencast {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Screencast {
    fn start(port: u16, path: &str, recorder: Arc<Recorder>) -> io::Result<Screencast> {
        let stream = TcpStream::connect(("127.0.0.1", port))?;
        let (mut socket, _) =
            tungstenite::client(format!("ws://127.0.0.1:{port}{path}"), stream)
                .map_err(|e| io::Error::other(format!("the debugging protocol: {e}")))?;
        socket.get_mut().set_read_timeout(Some(WAKE))?;
        let mut pages = Pages::new(recorder);
        pages.send(
            &mut socket,
            None,
            "Target.setDiscoverTargets",
            json!({"discover": true}),
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = thread::spawn(move || {
            while !stopping.load(Ordering::SeqCst) {
                match socket.read() {
                    Ok(Message::Text(text)) => {
                        if let Ok(message) = serde_json::from_str::<Value>(&text) {
                            pages.take(&mut socket, &message);
                        }
                    }
                    Ok(Message::Close(_)) => break,
                    Ok(_) => {}
                    Err(tungstenite::Error::Io(e))
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => break,
                }
            }
            let _ = socket.close(None);
        });
        Ok(Screencast {
            stop,
            thread: Some(thread),
        })
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// What the screencast knows of the browser's pages, and the records it writes of them.
struct Pages {
    recorder: Arc<Recorder>,
    next_id: u64,
    /// The page each attach request is for, by the request's id.
    attaching: HashMap<u64, String>,
    /// The page of each session of the protocol.
    sessions: HashMap<String, String>,
    /// The URL and the title of each open page, as the browser last reported them.
    open: HashMap<String, (String, String)>,
}

impl Pages {
    fn new(recorder: Arc<Recorder>) -> Self {
        Pages {
            recorder,
            next_id: 0,
            attaching: HashMap::new(),
            sessions: HashMap::new(),
            open: HashMap::new(),
        }
    }

    /// One request of the protocol, on the browser or on one page's session. Its id.
    fn send(
        &mut self,
        socket: &mut WebSocket<TcpStream>,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> u64 {
        self.next_id += 1;
        let mut message = json!({"id": self.next_id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        if let Err(error) = socket.send(Message::text(message.to_string())) {
            eprintln!("the screencast could not send {method}: {error}");
        }
        self.next_id
    }

    fn page(&self, page_id: &str, happened: &str) {
        let (url, title) = self.open.get(page_id).cloned().unwrap_or_default();
        self.recorder.emit(Event::BrowserPage(BrowserPage {
            page_id: page_id.to_string(),
            happened: happened.to_string(),
            url,
            title,
        }));
    }

    /// One message of the browser: a reply, or an event.
    fn take(&mut self, socket: &mut WebSocket<TcpStream>, message: &Value) {
        if let Some(id) = message["id"].as_u64() {
            // The reply to an attach names the page's session: start its screencast.
            if let (Some(page_id), Some(session)) = (
                self.attaching.remove(&id),
                message["result"]["sessionId"].as_str(),
            ) {
                self.sessions.insert(session.to_string(), page_id);
                self.send(
                    socket,
                    Some(session),
                    "Page.startScreencast",
                    json!({"format": "jpeg", "quality": QUALITY, "maxWidth": WIDTH,
                           "maxHeight": HEIGHT}),
                );
            }
            return;
        }
        let params = &message["params"];
        let info = &params["targetInfo"];
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        match message["method"].as_str().unwrap_or_default() {
            "Target.targetCreated" if info["type"] == "page" => {
                let page_id = text(&info["targetId"]);
                self.open
                    .insert(page_id.clone(), (text(&info["url"]), text(&info["title"])));
                self.page(&page_id, "opened");
                let id = self.send(
                    socket,
                    None,
                    "Target.attachToTarget",
                    json!({"targetId": page_id, "flatten": true}),
                );
                self.attaching.insert(id, page_id);
            }
            "Target.targetInfoChanged" => {
                let page_id = text(&info["targetId"]);
                let (url, title) = (text(&info["url"]), text(&info["title"]));
                if let Some(known) = self.open.get_mut(&page_id) {
                    let navigated = known.0 != url;
                    *known = (url, title);
                    if navigated {
                        self.page(&page_id, "navigated");
                    }
                }
            }
            "Target.targetDestroyed" => {
                let page_id = text(&params["targetId"]);
                if self.open.contains_key(&page_id) {
                    self.page(&page_id, "closed");
                    self.open.remove(&page_id);
                }
            }
            "Target.detachedFromTarget" => {
                self.sessions.remove(&text(&params["sessionId"]));
            }
            "Page.screencastFrame" => {
                let session = text(&message["sessionId"]);
                self.send(
                    socket,
                    Some(&session),
                    "Page.screencastFrameAck",
                    json!({"sessionId": params["sessionId"]}),
                );
                let Some(page_id) = self.sessions.get(&session) else {
                    return;
                };
                self.recorder.emit(Event::BrowserFrame(BrowserFrame {
                    page_id: page_id.clone(),
                    data: text(&params["data"]),
                    metadata: params["metadata"].clone(),
                }));
            }
            _ => {}
        }
    }
}

/// The tool server `browser` of one work order: Playwright's browser tool, a child of the main
/// process for each connection, attached to the running browser.
pub struct BrowserTool {
    store: Arc<Store>,
    ids: Arc<Ids>,
    context: WorkContext,
    /// The browser's debugging address.
    endpoint: String,
    workspace: PathBuf,
}

/// A tool call on its way to the child: what the row of `tool_calls` needs of its request.
struct Pending {
    tool_call_id: String,
    tool: String,
    arguments: Value,
    started_at: String,
    clock: Instant,
}

impl Connection for BrowserTool {
    fn name(&self) -> &'static str {
        SERVER_NAME
    }

    fn serve(&self, stream: UnixStream) {
        let mut command = process::command(PLAYWRIGHT_MCP);
        command
            .args(["--cdp-endpoint", &self.endpoint])
            .current_dir(&self.workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                eprintln!("{PLAYWRIGHT_MCP} did not start: {error}");
                let _ = stream.shutdown(Shutdown::Both);
                return;
            }
        };
        let (Some(to_child), Some(from_child), Ok(reader)) =
            (child.stdin.take(), child.stdout.take(), stream.try_clone())
        else {
            end_group(&mut child);
            return;
        };
        let pending: Arc<Mutex<HashMap<String, Pending>>> = Arc::new(Mutex::new(HashMap::new()));
        let requests = {
            let (pending, ids) = (pending.clone(), self.ids.clone());
            thread::spawn(move || pass_requests(reader, to_child, &pending, &ids))
        };
        let mut out = stream;
        for line in BufReader::new(from_child).lines() {
            let Ok(line) = line else { break };
            self.reply(&line, &pending);
            let mut line = line;
            line.push('\n');
            if out.write_all(line.as_bytes()).is_err() {
                break;
            }
        }
        // The child is done, or the agent is: close both ends, so the other thread ends too.
        let _ = out.shutdown(Shutdown::Both);
        end_group(&mut child);
        let _ = requests.join();
    }
}

/// Each line of the agent's side goes on to the child. A `tools/call` request is kept by its id
/// until its reply comes back. When the agent's side closes, so does the child's stdin.
fn pass_requests(
    from_agent: UnixStream,
    mut to_child: ChildStdin,
    pending: &Mutex<HashMap<String, Pending>>,
    ids: &Ids,
) {
    for line in BufReader::new(from_agent).lines() {
        let Ok(mut line) = line else { break };
        if let Ok(message) = serde_json::from_str::<Value>(&line)
            && message["method"] == "tools/call"
            && let Some(id) = message.get("id")
        {
            let params = &message["params"];
            pending.lock().unwrap().insert(
                id.to_string(),
                Pending {
                    tool_call_id: ids.next('T'),
                    tool: params["name"].as_str().unwrap_or_default().to_string(),
                    arguments: if params["arguments"].is_object() {
                        params["arguments"].clone()
                    } else {
                        json!({})
                    },
                    started_at: now(),
                    clock: Instant::now(),
                },
            );
        }
        line.push('\n');
        if to_child.write_all(line.as_bytes()).is_err() {
            break;
        }
    }
}

impl BrowserTool {
    /// One line of the child: the reply to a kept call becomes its row of `tool_calls`, with the
    /// result whole or the error, before the reply goes on to the agent.
    fn reply(&self, line: &str, pending: &Mutex<HashMap<String, Pending>>) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let answered = message.get("result").is_some() || message.get("error").is_some();
        let Some(id) = message.get("id").filter(|_| answered) else {
            return;
        };
        let Some(call) = pending.lock().unwrap().remove(&id.to_string()) else {
            return;
        };
        let result = &message["result"];
        let error = message["error"]["message"]
            .as_str()
            .map(str::to_string)
            .or_else(|| (result["isError"] == true).then(|| content_text(result)));
        let duration_ms = (call.clock.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0;
        let row = json!({
            "tool_call_id": call.tool_call_id,
            "work_order_id": self.context.work_order_id,
            "session_id": self.context.session_id.lock().unwrap().clone(),
            "tool": call.tool,
            "arguments": call.arguments,
            "result": (!result.is_null()).then(|| result.to_string()),
            "error": error,
            "started_at": call.started_at,
            "duration_ms": duration_ms,
        });
        let at = Station {
            tool_call_id: Some(call.tool_call_id.clone()),
            ..Station::new(
                AGENT,
                &self.context.prompt_id,
                self.context.pass,
                Some(self.context.work_order_id.clone()),
            )
        };
        if let Err(error) = self.store.insert(&at, "tool_calls", vec![row]) {
            eprintln!("the row of {}: {error}", call.tool_call_id);
        }
    }
}

/// The text parts of a tool result, joined.
fn content_text(result: &Value) -> String {
    result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
