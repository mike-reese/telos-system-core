//! The inspect tool: the report of a real run, and the classification of reads.

mod common;

use std::process::Stdio;
use std::time::Duration;

use common::{BINARY, Running, null_configuration};
use serde_json::json;
use telos_system_core::agent::{claude_actions, codex_actions};
use telos_system_core::inspect::reads_of_command;
use telos_system_core::process::command;

const TASK: &str = "Find the word on the page and post it.";

fn inspect(args: &[&str]) -> String {
    let output = command(BINARY)
        .arg("inspect")
        .args(args)
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn inspect_reports_each_step_of_each_pass_and_the_work_order() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, Duration::from_secs(60));
    let report = inspect(&[running.records_file.to_str().unwrap()]);
    assert!(report.contains("Pass 1") && report.contains("Pass 2"));
    for step in ["capture", "truth_commit", "context_assemble"] {
        assert!(report.contains(step), "{step}");
    }
    assert!(report.contains("Work order W-0001"));
}

#[test]
fn inspect_prints_the_exact_input_of_one_step() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, Duration::from_secs(60));
    let calls = inspect(&[
        running.records_file.to_str().unwrap(),
        "--pass",
        "1",
        "--step",
        "decide",
    ]);
    assert!(calls.contains("Pass 1 · decide · null_form"));
    assert!(calls.contains("(no model call)"));
}

#[test]
fn each_read_of_a_command_gets_its_class() {
    let line = "sed -n 1,20p /var/lib/system/briefs/W-0002/context/R-0003.txt \
                && cat tools/fetch.sh && curl -s http://127.0.0.1:8001/q7 && cat /etc/hosts \
                && curl -s https://example.org/a";
    let classes: Vec<(String, &str)> = reads_of_command(
        line,
        "/workspace",
        "/var/lib/system/briefs/W-0002",
        &["http://127.0.0.1:8001".into()],
    )
    .into_iter()
    .map(|r| (r.reference, r.class))
    .collect();
    let expected = [
        ("/var/lib/system/briefs/W-0002/context/R-0003.txt", "brief"),
        ("tools/fetch.sh", "workspace"),
        ("http://127.0.0.1:8001/q7", "environment"),
        ("/etc/hosts", "system"),
        ("https://example.org/a", "web"),
    ];
    assert_eq!(classes, expected.map(|(r, c)| (r.to_string(), c)));
}

#[test]
fn a_codex_command_line_is_unwrapped_into_one_shell_action() {
    let line = json!({"type": "item.completed", "item": {"id": "item_0", "type": "command_execution",
        "command": "/usr/bin/bash -lc 'cat note.txt'", "aggregated_output": "hello\n", "exit_code": 0, "status": "completed"}});
    let actions = codex_actions(&line);
    assert_eq!(actions.len(), 1);
    assert_eq!(
        (actions[0].tool.as_str(), actions[0].reference.as_str()),
        ("shell", "cat note.txt")
    );
    assert_eq!(
        (actions[0].exit_code, actions[0].output_chars),
        (Some(0), Some(6))
    );
}

#[test]
fn a_claude_tool_use_names_the_file_it_read() {
    let event = json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "name": "Read", "input": {"file_path": "/workspace/notes.md"}}]}});
    let actions = claude_actions(&event);
    assert_eq!(
        (actions[0].tool.as_str(), actions[0].reference.as_str()),
        ("Read", "/workspace/notes.md")
    );
}
