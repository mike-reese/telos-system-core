//! Shared inputs of the tests: a configuration, a small environment, and a running process.
//!
//! The process runs as it runs in the image: `serve` with a configuration file, a records file,
//! an empty workspace, and a real Dolt store. A prompt enters by the one call.

#![allow(dead_code)]

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use tiny_http::{Header, Response, Server};

use telos_system_core::registry::SLOTS;

pub const BINARY: &str = env!("CARGO_BIN_EXE_telos-system-core");

/// Every slot at `null_form`, unless `forms` names another form. Params are the examples.
pub fn configuration(
    forms: &[(&str, &str)],
    agent: &str,
    model: &str,
    effort: &str,
    time_limit_s: f64,
) -> Value {
    let slots: serde_json::Map<String, Value> = SLOTS
        .iter()
        .map(|slot| {
            let name = forms
                .iter()
                .find(|(s, _)| *s == slot.name)
                .map(|(_, f)| *f)
                .unwrap_or("null_form");
            let form = slot.form(name).expect("a registered form");
            let params: serde_json::Map<String, Value> = form
                .params
                .iter()
                .map(|p| (p.name.to_string(), json!(p.example)))
                .collect();
            (
                slot.name.to_string(),
                json!({"form": name, "params": params}),
            )
        })
        .collect();
    json!({
        "slots": slots,
        "controls": {"agent_harness": agent, "model_id": model, "reasoning_effort": effort},
        "model": {"id": model, "endpoint": "none"},
        "start_state": "empty",
        "limits": {"confidence_threshold": 0.9, "time_limit_s": time_limit_s, "spending_limit_usd": 1.0},
    })
}

pub fn null_configuration() -> Value {
    configuration(&[], "none", "gpt-6-sol", "medium", 120.0)
}

pub fn standard_forms() -> Vec<(&'static str, &'static str)> {
    SLOTS
        .iter()
        .map(|s| (s.name, s.forms.iter().find(|f| f.standard).unwrap().name))
        .collect()
}

/// A page with one word, and a place to post it. It keeps every post it received.
pub struct Environment {
    pub url: String,
    pub word: String,
    pub posts: Arc<Mutex<Vec<Value>>>,
    server: Arc<Server>,
}

impl Environment {
    pub fn start() -> Environment {
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let port = server.server_addr().to_ip().unwrap().port();
        let posts = Arc::new(Mutex::new(vec![]));
        let word = "kestrel".to_string();
        let (serving, kept, answer) = (server.clone(), posts.clone(), word.clone());
        thread::spawn(move || {
            for mut request in serving.incoming_requests() {
                let (status, kind, body) = match (request.method().as_str(), request.url()) {
                    ("GET", "/") => (
                        200,
                        "text/html",
                        format!(
                            "<html><body><p>The word is <b>{answer}</b>.</p><p>Post it as JSON {{\"word\": \"...\"}} to /answer.</p></body></html>"
                        ),
                    ),
                    ("POST", _) => {
                        let mut text = String::new();
                        let _ = request.as_reader().read_to_string(&mut text);
                        let posted: Value =
                            serde_json::from_str(&text).unwrap_or(json!({"raw": text}));
                        let right = posted["word"] == answer.as_str();
                        kept.lock().unwrap().push(posted);
                        let message = if right {
                            "correct, you are done"
                        } else {
                            "wrong"
                        };
                        (
                            200,
                            "application/json",
                            json!({"ok": right, "message": message}).to_string(),
                        )
                    }
                    _ => (404, "text/plain", "not found".to_string()),
                };
                let header = Header::from_bytes("Content-Type", kind).unwrap();
                let _ = request.respond(
                    Response::from_string(body)
                        .with_status_code(status)
                        .with_header(header),
                );
            }
        });
        Environment {
            url: format!("http://127.0.0.1:{port}"),
            word,
            posts,
            server,
        }
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// One `serve` process with its own directories.
pub struct Running {
    _root: TempDir,
    pub telemetry: PathBuf,
    pub workspace: PathBuf,
    pub port: u16,
    pub key: String,
    child: Child,
}

impl Running {
    pub fn start(configuration: &Value, environment_url: &str, sandbox: &str) -> Running {
        let root = tempfile::tempdir().unwrap();
        let telemetry = root.path().join("telemetry");
        let workspace = root.path().join("workspace");
        fs::create_dir(&telemetry).unwrap();
        fs::create_dir(&workspace).unwrap();
        let config = root.path().join("config.json");
        fs::write(&config, configuration.to_string()).unwrap();
        let port = free_port();
        let key = "key-1".to_string();
        let child = Command::new(BINARY)
            .arg("serve")
            .arg("--config")
            .arg(&config)
            .arg("--telemetry-dir")
            .arg(&telemetry)
            .arg("--workspace-dir")
            .arg(&workspace)
            .args([
                "--environment-url",
                environment_url,
                "--key",
                &key,
                "--commit",
                &"0".repeat(40),
            ])
            .args(["--port", &port.to_string(), "--agent-sandbox", sandbox])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Running {
            _root: root,
            telemetry,
            workspace,
            port,
            key,
            child,
        }
    }

    pub fn records(&self) -> Vec<Value> {
        fs::read_to_string(self.telemetry.join("records.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    pub fn count(&self, event: &str) -> usize {
        self.records()
            .iter()
            .filter(|r| r["event"] == event)
            .count()
    }

    pub fn wait_for(&mut self, event: &str, at_least: usize, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.count(event) >= at_least {
                return;
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                let mut error = String::new();
                if let Some(stderr) = self.child.stderr.as_mut() {
                    let _ = stderr.read_to_string(&mut error);
                }
                panic!("the process ended ({status}): {error}");
            }
            thread::sleep(Duration::from_millis(200));
        }
        panic!("no {at_least} {event} records within {timeout:?}");
    }

    pub fn submit(&self, task: &str) -> Value {
        let body = json!({"contract_version": "0.13.0", "task": task, "key": self.key});
        let reply = ureq::post(&format!(
            "http://127.0.0.1:{}/interface/submissions",
            self.port
        ))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string())
        .unwrap();
        assert_eq!(reply.status(), 201);
        serde_json::from_str(&reply.into_string().unwrap()).unwrap()
    }

    /// Wait for `ready`, submit the task, and wait for the terminal. Return every record.
    pub fn run(&mut self, task: &str, timeout: Duration) -> Vec<Value> {
        self.wait_for("ready", 1, Duration::from_secs(30));
        self.submit(task);
        self.wait_for("terminal", 1, timeout);
        self.records()
    }

    pub fn stop(&mut self) -> Option<i32> {
        if let Ok(None) = self.child.try_wait() {
            let _ = Command::new("kill")
                .arg(self.child.id().to_string())
                .status();
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if let Ok(Some(status)) = self.child.try_wait() {
                    return status.code();
                }
                thread::sleep(Duration::from_millis(100));
            }
            let _ = self.child.kill();
        }
        self.child.wait().ok().and_then(|s| s.code())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn steps(records: &[Value]) -> Vec<&Value> {
    records
        .iter()
        .filter(|r| r["event"] == "step")
        .map(|r| &r["payload"])
        .collect()
}

pub fn terminal(records: &[Value]) -> &Value {
    &records
        .iter()
        .rev()
        .find(|r| r["event"] == "terminal")
        .unwrap()["payload"]
}

pub fn dolt_json(dir: &Path, query: &str) -> Value {
    let output = Command::new("dolt")
        .args(["sql", "-r", "json", "-q", query])
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
