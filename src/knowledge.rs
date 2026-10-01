//! The agent's knowledge tools: `read`, `discover`, and `add_knowledge`, on the store.
//!
//! The slot `agent_tools` chooses them. With `knowledge`, the main process listens on a Unix
//! socket in the data directory while the agent works, and the agent tool starts
//! `telos-system-core tools --socket <path>`: an MCP server over stdio that passes each JSON-RPC
//! line to the socket and each reply back. The main process answers every call, so each read
//! and write a call makes is one store event of the station `agent` with the call's id, and the
//! call itself is one row of `tool_calls`, written last. Only the main process prints records.
//!
//! A record the agent adds is stored at once, with the principal `agent` and the channel `tool`.
//! It joins the next pass's records at `interpret`; `retain` does not store it again.
//!
//! The socket and the relay serve any tool server of the system: a `Connection` says what the
//! main process does with each connection. The knowledge tools answer each line themselves; the
//! browser tool passes each line to its own child (`browser.rs`).

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use serde_json::{Value, json};

use crate::errors::Result;
use crate::steps::Ids;
use crate::store::{AGENT, Station, Store};
use crate::tools::ToolServerCommand;
use crate::values::{AGENT as AGENT_PRINCIPAL, Record, TOOL, now};

/// The name of the tool server, as the agent tool lists it.
pub const SERVER_NAME: &str = "knowledge";
/// The socket, in the data directory.
pub const SOCKET_FILE: &str = "tools.sock";
/// The MCP version this server speaks when the client names none.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// What the tool calls of one work order belong to.
#[derive(Debug, Clone)]
pub struct WorkContext {
    pub prompt_id: String,
    pub pass: i64,
    pub work_order_id: String,
    /// The agent tool's own id of the session, once its stream has named it.
    pub session_id: Arc<Mutex<Option<String>>>,
}

/// The tools as the agent tool lists them. Each description says what the tool does and what
/// it returns.
pub fn tool_list() -> Value {
    json!([
        {
            "name": "read",
            "description": "Read one item of the system's knowledge by its id: a record (R-), a part \
                of a record (C-), a statement (S-), or a work order (W-). Returns the item whole, \
                with its links to other items and the links from other items to it.",
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "string", "description": "The id of the item."}},
                "required": ["id"],
            },
        },
        {
            "name": "discover",
            "description": "List the system's knowledge. Returns every item with its id, kind, and \
                text, and every link between items.",
            "inputSchema": {"type": "object", "properties": {}},
        },
        {
            "name": "add_knowledge",
            "description": "Add one record of information to the system's knowledge. Returns the id \
                of the new record.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": {"type": "string", "description": "The information, whole."},
                    "label": {"type": "string", "description": "A short name for it."},
                },
                "required": ["text", "label"],
            },
        },
    ])
}

/// The kind of an item, its table, and its key, from the letter of its id.
fn table_of(id: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match id.split('-').next() {
        Some("R") => Some(("record", "information", "record_id")),
        Some("C") => Some(("component", "components", "component_id")),
        Some("S") => Some(("statement", "statements", "statement_id")),
        Some("W") => Some(("work_order", "work_orders", "work_order_id")),
        _ => None,
    }
}

fn link(from: &str, name: &str, to: &str) -> Value {
    json!({"from": from, "link": name, "to": to})
}

fn texts(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// The links out of one item, from its own row: a part is `part_of` its record, a statement is
/// `supported_by` its parts, a work order is `because` of its statements, and a record is `from`
/// its work order.
fn links_out(id: &str, kind: &str, row: &Value) -> Vec<Value> {
    match kind {
        "component" => vec![link(
            id,
            "part_of",
            row["record_id"].as_str().unwrap_or_default(),
        )],
        "statement" => texts(&row["support"])
            .iter()
            .map(|c| link(id, "supported_by", c))
            .collect(),
        "work_order" => texts(&row["reason"])
            .iter()
            .map(|s| link(id, "because", s))
            .collect(),
        _ => row["work_order_id"]
            .as_str()
            .map(|w| vec![link(id, "from", w)])
            .unwrap_or_default(),
    }
}

/// The three tools of one work order, on the store.
pub struct Knowledge {
    store: Arc<Store>,
    ids: Arc<Ids>,
    context: WorkContext,
    /// The records the agent added, for the next pass.
    added: Mutex<Vec<Record>>,
}

/// What a tool server does with each connection of `tools --socket`.
pub trait Connection: Send + Sync + 'static {
    /// The name of the server, as the agent tool lists it.
    fn name(&self) -> &'static str;
    /// Answer one connection until it closes.
    fn serve(&self, stream: UnixStream);
}

impl Connection for Knowledge {
    fn name(&self) -> &'static str {
        SERVER_NAME
    }

    fn serve(&self, stream: UnixStream) {
        answer_lines(self, stream);
    }
}

impl Knowledge {
    pub fn new(store: Arc<Store>, ids: Arc<Ids>, context: WorkContext) -> Self {
        Knowledge {
            store,
            ids,
            context,
            added: Mutex::new(vec![]),
        }
    }

    /// The records the agent added, in order. Each is returned once.
    pub fn added(&self) -> Vec<Record> {
        self.added.lock().unwrap().drain(..).collect()
    }

    /// One tool call: its reads and writes, then its row in `tool_calls`. It returns the result,
    /// or the error the agent gets.
    pub fn call(&self, tool: &str, arguments: &Value) -> std::result::Result<Value, String> {
        let tool_call_id = self.ids.next('T');
        let at = Station {
            tool_call_id: Some(tool_call_id.clone()),
            ..Station::new(
                AGENT,
                &self.context.prompt_id,
                self.context.pass,
                Some(self.context.work_order_id.clone()),
            )
        };
        let started_at = now();
        let clock = Instant::now();
        let outcome = match tool {
            "read" => self.read(&at, arguments),
            "discover" => self.discover(&at).map_err(|e| e.to_string()),
            "add_knowledge" => self.add(&at, arguments),
            other => Err(format!("there is no tool {other:?}")),
        };
        let duration_ms = (clock.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0;
        let session_id = self.context.session_id.lock().unwrap().clone();
        let arguments = if arguments.is_object() {
            arguments.clone()
        } else {
            json!({})
        };
        let row = json!({
            "tool_call_id": tool_call_id,
            "work_order_id": self.context.work_order_id,
            "session_id": session_id,
            "tool": tool,
            "arguments": arguments,
            "result": outcome.as_ref().ok().map(Value::to_string),
            "error": outcome.as_ref().err(),
            "started_at": started_at,
            "duration_ms": duration_ms,
        });
        self.store
            .insert(&at, "tool_calls", vec![row])
            .map_err(|e| e.to_string())?;
        outcome
    }

    /// One item, whole, with its links out and in. A statement is its current version, or its
    /// last one when none is current.
    fn read(&self, at: &Station, arguments: &Value) -> std::result::Result<Value, String> {
        let id = arguments["id"]
            .as_str()
            .ok_or("give the id of an item: R-, C-, S-, or W-")?;
        let Some((kind, table, key)) = table_of(id) else {
            return Err(format!(
                "{id:?} is not the id of an item: R-, C-, S-, or W-"
            ));
        };
        let order = if kind == "statement" {
            " ORDER BY current DESC, version DESC LIMIT 1"
        } else {
            ""
        };
        let rows = self
            .store
            .select(
                at,
                table,
                key,
                &format!("SELECT * FROM {table} WHERE {key} = ?{order}"),
                (id,),
            )
            .map_err(|e| e.to_string())?;
        let Some(item) = rows.into_iter().next() else {
            return Err(format!("there is no item {id}"));
        };
        let links_in = self.links_in(at, id, kind).map_err(|e| e.to_string())?;
        Ok(json!({
            "id": id,
            "kind": kind,
            "item": item,
            "links_out": links_out(id, kind, &item),
            "links_in": links_in,
        }))
    }

    /// The links into one item: the parts of a record, the statements a part supports, the work
    /// orders a statement is the reason of, and the records a work order brought.
    fn links_in(&self, at: &Station, id: &str, kind: &str) -> Result<Vec<Value>> {
        let (table, key, sql, name) = match kind {
            "record" => (
                "components",
                "component_id",
                "SELECT component_id FROM components WHERE record_id = ?",
                "part_of",
            ),
            "component" => (
                "statements",
                "statement_id",
                "SELECT statement_id FROM statements \
                 WHERE current = TRUE AND JSON_CONTAINS(support, JSON_QUOTE(?))",
                "supported_by",
            ),
            "statement" => (
                "work_orders",
                "work_order_id",
                "SELECT work_order_id FROM work_orders WHERE JSON_CONTAINS(reason, JSON_QUOTE(?))",
                "because",
            ),
            _ => (
                "information",
                "record_id",
                "SELECT record_id FROM information WHERE work_order_id = ?",
                "from",
            ),
        };
        let rows = self.store.select(at, table, key, sql, (id,))?;
        Ok(rows
            .iter()
            .map(|row| link(row[key].as_str().unwrap_or_default(), name, id))
            .collect())
    }

    /// Every item with its id, kind, and text, and every link.
    fn discover(&self, at: &Station) -> Result<Value> {
        let store = &self.store;
        let records = store.select(
            at,
            "information",
            "record_id",
            "SELECT record_id, content, work_order_id FROM information ORDER BY seq",
            (),
        )?;
        let components = store.select(
            at,
            "components",
            "component_id",
            "SELECT component_id, record_id, text FROM components ORDER BY component_id",
            (),
        )?;
        let statements = store.select(
            at,
            "statements",
            "statement_id",
            "SELECT statement_id, text, support FROM statements WHERE current = TRUE \
             ORDER BY statement_id",
            (),
        )?;
        let orders = store.select(
            at,
            "work_orders",
            "work_order_id",
            "SELECT work_order_id, goal, reason FROM work_orders ORDER BY work_order_id",
            (),
        )?;
        let mut items = vec![];
        let mut links = vec![];
        for (rows, kind, key, text) in [
            (&records, "record", "record_id", "content"),
            (&components, "component", "component_id", "text"),
            (&statements, "statement", "statement_id", "text"),
            (&orders, "work_order", "work_order_id", "goal"),
        ] {
            for row in rows {
                let id = row[key].as_str().unwrap_or_default();
                items.push(json!({"id": id, "kind": kind, "text": row[text]}));
                links.extend(links_out(id, kind, row));
            }
        }
        Ok(json!({"items": items, "links": links}))
    }

    /// One record of information, from the agent through the tool. The only check is that the
    /// row is written.
    fn add(&self, at: &Station, arguments: &Value) -> std::result::Result<Value, String> {
        let (Some(text), Some(label)) = (arguments["text"].as_str(), arguments["label"].as_str())
        else {
            return Err("give the text and a label".into());
        };
        let record = Record {
            record_id: self.ids.next('R'),
            principal: Some(AGENT_PRINCIPAL.into()),
            channel: Some(TOOL.into()),
            label: label.into(),
            content: text.into(),
            work_order_id: Some(self.context.work_order_id.clone()),
            received_at: now(),
        };
        self.store
            .add_records(std::slice::from_ref(&record), at)
            .map_err(|e| e.to_string())?;
        let id = record.record_id.clone();
        self.added.lock().unwrap().push(record);
        Ok(json!({"record_id": id}))
    }

    /// The answer to one JSON-RPC line, or None for a notification.
    pub fn answer(&self, line: &str) -> Option<Value> {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return Some(json!({"jsonrpc": "2.0", "id": null,
                               "error": {"code": -32700, "message": "the line is not JSON"}}));
        };
        let id = message.get("id").cloned()?;
        let method = message.get("method").and_then(Value::as_str)?;
        let params = &message["params"];
        let result = match method {
            "initialize" => json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION")},
            }),
            "ping" => json!({}),
            "tools/list" => json!({"tools": tool_list()}),
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or_default();
                let (text, error) = match self.call(name, &params["arguments"]) {
                    Ok(result) => (result.to_string(), false),
                    Err(message) => (message, true),
                };
                json!({"content": [{"type": "text", "text": text}], "isError": error})
            }
            other => {
                return Some(json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": format!("there is no method {other}")}}));
            }
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }
}

/// The slot `agent_tools`: what the agent gets from the system while it works. It is not a
/// step; it shapes the inner loop.
pub trait AgentTools: Send + Sync {
    /// Start serving one work order, or None when the agent gets no tools.
    fn serve(&self, context: WorkContext) -> io::Result<Option<ToolServer<Knowledge>>>;
}

/// `null_form`: the agent gets no tools. The plain agent.
pub struct NoTools;

impl AgentTools for NoTools {
    fn serve(&self, _context: WorkContext) -> io::Result<Option<ToolServer<Knowledge>>> {
        Ok(None)
    }
}

/// `knowledge`: the three tools on the store, served on `socket`, reached through
/// `executable tools --socket <socket>`.
pub struct KnowledgeTools {
    pub store: Arc<Store>,
    pub ids: Arc<Ids>,
    pub socket: PathBuf,
    pub executable: PathBuf,
}

impl AgentTools for KnowledgeTools {
    fn serve(&self, context: WorkContext) -> io::Result<Option<ToolServer<Knowledge>>> {
        let knowledge = Knowledge::new(self.store.clone(), self.ids.clone(), context);
        ToolServer::start(&self.socket, &self.executable, knowledge).map(Some)
    }
}

/// The socket the main process serves while an agent works, for one tool server.
pub struct ToolServer<C: Connection> {
    socket: PathBuf,
    executable: PathBuf,
    connection: Arc<C>,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
    streams: Arc<Mutex<Vec<UnixStream>>>,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl<C: Connection> ToolServer<C> {
    /// Listen on `socket` and answer each connection in a thread of its own. `executable` is
    /// the binary whose `tools` command reaches the socket.
    pub fn start(socket: &Path, executable: &Path, connection: C) -> io::Result<ToolServer<C>> {
        let _ = fs::remove_file(socket);
        let listener = UnixListener::bind(socket)?;
        let connection = Arc::new(connection);
        let stop = Arc::new(AtomicBool::new(false));
        let streams: Arc<Mutex<Vec<UnixStream>>> = Arc::new(Mutex::new(vec![]));
        let workers: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(vec![]));
        let accept = {
            let (connection, stop, streams, workers) = (
                connection.clone(),
                stop.clone(),
                streams.clone(),
                workers.clone(),
            );
            thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let Ok(kept) = stream.try_clone() else {
                        continue;
                    };
                    streams.lock().unwrap().push(kept);
                    let connection = connection.clone();
                    workers
                        .lock()
                        .unwrap()
                        .push(thread::spawn(move || connection.serve(stream)));
                }
            })
        };
        Ok(ToolServer {
            socket: socket.to_path_buf(),
            executable: executable.to_path_buf(),
            connection,
            stop,
            accept: Some(accept),
            streams,
            workers,
        })
    }

    /// The command the agent tool starts to reach this server.
    pub fn command(&self) -> ToolServerCommand {
        ToolServerCommand {
            name: self.connection.name().into(),
            command: self.executable.clone(),
            args: vec![
                "tools".into(),
                "--socket".into(),
                self.socket.display().to_string(),
            ],
        }
    }

    /// Stop serving. No call is answered after it returns. It returns what served the calls.
    pub fn stop(mut self) -> Arc<C> {
        self.stop.store(true, Ordering::SeqCst);
        // One connection wakes the accept, which then sees the stop.
        if UnixStream::connect(&self.socket).is_ok()
            && let Some(accept) = self.accept.take()
        {
            let _ = accept.join();
        }
        for stream in self.streams.lock().unwrap().iter() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        let workers: Vec<JoinHandle<()>> = self.workers.lock().unwrap().drain(..).collect();
        for worker in workers {
            let _ = worker.join();
        }
        let _ = fs::remove_file(&self.socket);
        self.connection.clone()
    }
}

/// One connection: each line a JSON-RPC message, each answer one line back.
fn answer_lines(knowledge: &Knowledge, stream: UnixStream) {
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(answer) = knowledge.answer(&line) {
            let mut text = answer.to_string();
            text.push('\n');
            if out.write_all(text.as_bytes()).is_err() {
                break;
            }
        }
    }
    // The client is done. The server keeps a clone of the stream, so close it for both.
    let _ = out.shutdown(Shutdown::Both);
}

/// `telos-system-core tools --socket <path>`: an MCP server over stdio that the agent tool
/// starts, the same for every tool server. Each line of stdin goes to the socket, and each line
/// of the socket to stdout, which is the agent tool's pipe. It ends when the socket closes.
pub fn relay(socket: &Path) -> io::Result<()> {
    let stream = UnixStream::connect(socket)?;
    let mut to_socket = stream.try_clone()?;
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(mut line) = line else { break };
            line.push('\n');
            if to_socket.write_all(line.as_bytes()).is_err() {
                break;
            }
        }
        let _ = to_socket.shutdown(Shutdown::Write);
    });
    let mut out = io::stdout().lock();
    for line in BufReader::new(stream).lines() {
        let mut line = line?;
        line.push('\n');
        out.write_all(line.as_bytes())?;
        out.flush()?;
    }
    Ok(())
}
