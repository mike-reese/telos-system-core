//! The slot `agent_browser` with `chromium`: the browser starts, one navigation goes through the
//! `browser` server by the relay, and the run holds its page record, its frames, and its row of
//! `tool_calls`. No model is called: the test speaks for the agent. It needs `chromium` and
//! `playwright-mcp` on the path, so it is marked like the live tests.
//! Run with `cargo test --test browser -- --ignored`.

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use common::{BINARY, Environment, configuration};
use serde_json::{Value, json};
use telos_system_core::composition::build_system;
use telos_system_core::knowledge::WorkContext;
use telos_system_core::process::command;
use telos_system_core::store::Station;
use telos_system_core::telemetry::Recorder;

/// Speak for the agent through `tools --socket`, as the agent tool does: each message as one
/// line, and after each request, every line until its reply. Then close, and wait for the end.
fn converse(socket: &str, messages: &[Value]) -> Vec<Value> {
    let mut tools = command(BINARY)
        .args(["tools", "--socket", socket])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = tools.stdin.take().unwrap();
    let mut lines = BufReader::new(tools.stdout.take().unwrap()).lines();
    let mut replies = vec![];
    for message in messages {
        writeln!(stdin, "{message}").unwrap();
        let Some(id) = message.get("id") else {
            continue;
        };
        for line in lines.by_ref() {
            let reply: Value = serde_json::from_str(&line.unwrap()).unwrap();
            let answered = reply.get("id") == Some(id);
            replies.push(reply);
            if answered {
                break;
            }
        }
    }
    drop(stdin);
    assert!(tools.wait().unwrap().success());
    replies
}

fn records(root: &Path) -> Vec<Value> {
    fs::read_to_string(root.join("records.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
#[ignore = "needs chromium and playwright-mcp on the path"]
fn a_navigation_through_the_browser_server_is_one_page_record_frames_and_one_tool_call_row() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let environment = Environment::start();
    let page = format!("{}/", environment.url);
    let config = configuration(
        &[("agent_browser", "chromium")],
        "none",
        "gpt-6-luna",
        "medium",
        120.0,
    );
    let recorder = Recorder::to(Box::new(
        fs::File::create(root.path().join("records.jsonl")).unwrap(),
    ));
    let system = build_system(
        config,
        &workspace,
        &root.path().join("data"),
        &environment.url,
        "local",
        recorder,
    )
    .unwrap();
    let browser = &system.forms.agent_browser;
    browser.open().unwrap();
    let server = browser
        .serve(WorkContext {
            prompt_id: "prompt-1".into(),
            pass: 1,
            work_order_id: "W-0001".into(),
            session_id: Arc::new(Mutex::new(Some("session-1".into()))),
        })
        .unwrap()
        .expect("chromium serves the browser tool");
    let tool = server.command();
    assert_eq!(tool.name, "browser");
    let replies = converse(
        &tool.args[2],
        &[
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
                   "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                              "clientInfo": {"name": "test", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                   "params": {"name": "browser_navigate", "arguments": {"url": page}}}),
        ],
    );
    server.stop();
    // The page paints as it loads; its frames come while the screencast runs.
    thread::sleep(Duration::from_secs(2));
    browser.close();
    let navigated = replies.last().unwrap();
    assert_eq!(navigated["id"], 1);
    assert_ne!(navigated["result"]["isError"], true, "{navigated}");
    let records = records(root.path());
    let pages: Vec<&Value> = records
        .iter()
        .filter(|r| r["event"] == "browser_page" && r["payload"]["url"] == page.as_str())
        .collect();
    assert_eq!(pages.len(), 1, "{pages:?}");
    assert!(records.iter().any(|r| r["event"] == "browser_frame"));
    let rows = system
        .store
        .select(
            &Station::new("loop", "prompt-1", 1, None),
            "tool_calls",
            "tool_call_id",
            "SELECT * FROM tool_calls",
            (),
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (
            &rows[0]["tool"],
            &rows[0]["work_order_id"],
            &rows[0]["arguments"]
        ),
        (
            &json!("browser_navigate"),
            &json!("W-0001"),
            &json!({"url": page})
        )
    );
    system.close();
}
