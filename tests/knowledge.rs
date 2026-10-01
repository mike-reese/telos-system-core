//! The knowledge tools: calls spoken as MCP through `tools --socket`, on a real Dolt store, and a
//! record the agent adds reaching the next pass. No model is called: the test speaks for the
//! agent.

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use common::{BINARY, configuration};
use serde_json::{Value, json};
use telos_system_core::composition::build_system;
use telos_system_core::knowledge::{Knowledge, ToolServer, WorkContext};
use telos_system_core::outer::{Arrivals, run_pass};
use telos_system_core::process::command;
use telos_system_core::steps::{Ids, PromptState};
use telos_system_core::store::{Station, Store};
use telos_system_core::telemetry::Recorder;
use telos_system_core::tools::{AgentTool, CodexCli, ToolServerCommand};
use telos_system_core::values::Input;

const TASK: &str = "Find the word on the page and post it.";
const SAID: &str = "The page at / asks for the word kestrel.";

/// A recorder whose lines go to a file the test reads afterwards.
fn recorder(root: &Path) -> Recorder {
    Recorder::to(Box::new(
        fs::File::create(root.join("records.jsonl")).unwrap(),
    ))
}

fn records(root: &Path) -> Vec<Value> {
    fs::read_to_string(root.join("records.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn context(work_order_id: &str) -> WorkContext {
    WorkContext {
        prompt_id: "prompt-1".into(),
        pass: 1,
        work_order_id: work_order_id.into(),
        session_id: Arc::new(Mutex::new(Some("session-1".into()))),
    }
}

/// Speak for the agent: start `tools --socket`, as the agent tool does, write each message as
/// one line, and read every reply until the server closes.
fn speak(socket: &Path, messages: &[Value]) -> Vec<Value> {
    let mut tools = command(BINARY)
        .arg("tools")
        .arg("--socket")
        .arg(socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = tools.stdin.take().unwrap();
    for message in messages {
        writeln!(stdin, "{message}").unwrap();
    }
    drop(stdin);
    let replies = BufReader::new(tools.stdout.take().unwrap())
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert!(tools.wait().unwrap().success());
    replies
}

fn call(id: u64, tool: &str, arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
           "params": {"name": tool, "arguments": arguments}})
}

/// The opening of a session, as an MCP client makes it.
fn opening() -> Vec<Value> {
    vec![
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
               "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                          "clientInfo": {"name": "test", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    ]
}

/// A store with a tool server on it: the agent adds one record, then reads it back.
fn add_then_read(root: &Path) -> Arc<Store> {
    let store = Arc::new(Store::open(&root.join("store"), Arc::new(recorder(root))).unwrap());
    let socket = root.join("tools.sock");
    let knowledge = Knowledge::new(store.clone(), Arc::new(Ids::default()), context("W-0001"));
    let server = ToolServer::start(&socket, Path::new(BINARY), knowledge).unwrap();
    let mut messages = opening();
    messages.push(call(
        1,
        "add_knowledge",
        json!({"text": SAID, "label": "the word"}),
    ));
    messages.push(call(2, "read", json!({"id": "R-0001"})));
    speak(&socket, &messages);
    server.stop();
    store
}

#[test]
fn a_tool_call_through_the_tools_command_writes_its_row_in_tool_calls() {
    let root = tempfile::tempdir().unwrap();
    let store = add_then_read(root.path());
    let here = Station::new("loop", "prompt-1", 1, None);
    let rows = store
        .select(
            &here,
            "tool_calls",
            "tool_call_id",
            "SELECT * FROM tool_calls ORDER BY tool_call_id",
            (),
        )
        .unwrap();
    let read = &rows[1];
    assert_eq!(
        (&read["tool_call_id"], &read["tool"], &read["work_order_id"]),
        (&json!("T-0002"), &json!("read"), &json!("W-0001"))
    );
    assert_eq!(read["session_id"], "session-1");
    assert_eq!(read["arguments"], json!({"id": "R-0001"}));
    assert!(read["result"].as_str().unwrap().contains(SAID));
}

#[test]
fn the_reads_of_a_tool_call_name_the_agent_and_the_call() {
    let root = tempfile::tempdir().unwrap();
    add_then_read(root.path());
    let reads: Vec<Value> = records(root.path())
        .into_iter()
        .filter(|r| r["event"] == "store_read" && r["payload"]["tool_call_id"] == "T-0002")
        .collect();
    assert!(!reads.is_empty());
    for read in &reads {
        assert_eq!(read["payload"]["station"], "agent");
        assert_eq!(read["payload"]["work_order_id"], "W-0001");
    }
    assert_eq!(reads[0]["payload"]["table"], "information");
    assert_eq!(reads[0]["payload"]["ids"], json!(["R-0001"]));
}

#[test]
fn a_record_the_agent_adds_reaches_interpret_at_the_next_pass_once_and_is_stored_once() {
    let root = tempfile::tempdir().unwrap();
    let (workspace, data) = (root.path().join("workspace"), root.path().join("data"));
    fs::create_dir(&workspace).unwrap();
    let forms = [("retain", "dolt"), ("agent_tools", "knowledge")];
    let config = configuration(&forms, "none", "gpt-6-sol", "medium", 120.0);
    let system = build_system(
        config,
        &workspace,
        &data,
        "http://127.0.0.1:9",
        "local",
        recorder(root.path()),
    )
    .unwrap();
    system.recorder.begin("prompt-1");
    let mut state = PromptState::new(TASK, "prompt-1");
    // Pass 1: the plain decide gives the prompt as the first work order, W-0001.
    let first = Arrivals {
        inputs: vec![Input::Prompt(TASK.into())],
        added: vec![],
    };
    let next = run_pass(&system, &mut state, 1, first).unwrap();
    // While W-0001 is worked, the agent adds one record through its tool.
    let server = system
        .forms
        .agent_tools
        .serve(context("W-0001"))
        .unwrap()
        .unwrap();
    let socket = data.join("tools.sock");
    let mut messages = opening();
    messages.push(call(
        1,
        "add_knowledge",
        json!({"text": SAID, "label": "the word"}),
    ));
    let replies = speak(&socket, &messages);
    let reply: Value =
        serde_json::from_str(replies[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let added_id = reply["record_id"].as_str().unwrap().to_string();
    let added = server.stop().added();
    // Pass 2: the work result and the added record. The plain decide ends the loop as done.
    let end = run_pass(
        &system,
        &mut state,
        2,
        Arrivals {
            inputs: next.inputs,
            added,
        },
    )
    .unwrap_err();
    assert_eq!(end.status.as_str(), "completed", "{end}");
    let interpreted: Vec<(i64, Vec<String>)> = records(root.path())
        .iter()
        .filter(|r| r["event"] == "step" && r["payload"]["step"] == "interpret")
        .map(|r| {
            let ids = r["payload"]["read"]["record_ids"].as_array().unwrap();
            let ids = ids
                .iter()
                .map(|i| i.as_str().unwrap().to_string())
                .collect();
            (r["payload"]["pass"].as_i64().unwrap(), ids)
        })
        .collect();
    let passes: Vec<i64> = interpreted
        .iter()
        .filter(|(_, ids)| ids.contains(&added_id))
        .map(|(pass, ids)| {
            assert_eq!(ids.iter().filter(|i| **i == added_id).count(), 1);
            *pass
        })
        .collect();
    assert_eq!(passes, [2]);
    let here = Station::new("loop", "prompt-1", 2, None);
    let stored = system
        .store
        .select(
            &here,
            "information",
            "record_id",
            "SELECT record_id, channel FROM information WHERE record_id = ?",
            (added_id.as_str(),),
        )
        .unwrap();
    assert_eq!(stored, [json!({"record_id": added_id, "channel": "tool"})]);
    system.close();
}

#[test]
fn codex_takes_the_tool_server_from_the_flags_of_a_work_order() {
    let scratch = tempfile::tempdir().unwrap();
    let server = ToolServerCommand {
        name: "knowledge".into(),
        command: Path::new(BINARY).to_path_buf(),
        args: vec![
            "tools".into(),
            "--socket".into(),
            "/var/lib/system/tools.sock".into(),
        ],
    };
    let flags = CodexCli
        .tool_flags(std::slice::from_ref(&server), scratch.path())
        .unwrap();
    let output = command("codex")
        .args(["mcp", "get", "knowledge", "--json"])
        .args(&flags)
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    assert!(output.status.success());
    let got: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(got["transport"]["command"], json!(BINARY));
    assert_eq!(
        got["transport"]["args"],
        json!(["tools", "--socket", "/var/lib/system/tools.sock"])
    );
}

#[test]
fn codex_takes_the_browser_server_beside_the_knowledge_server_from_the_flags() {
    let scratch = tempfile::tempdir().unwrap();
    let server = |name: &str, socket: &str| ToolServerCommand {
        name: name.into(),
        command: Path::new(BINARY).to_path_buf(),
        args: vec!["tools".into(), "--socket".into(), socket.into()],
    };
    let servers = [
        server("knowledge", "/var/lib/system/tools.sock"),
        server("browser", "/var/lib/system/browser.sock"),
    ];
    let flags = CodexCli.tool_flags(&servers, scratch.path()).unwrap();
    let output = command("codex")
        .args(["mcp", "get", "browser", "--json"])
        .args(&flags)
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    assert!(output.status.success());
    let got: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        got["transport"]["args"],
        json!(["tools", "--socket", "/var/lib/system/browser.sock"])
    );
}
