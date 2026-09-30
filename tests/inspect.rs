//! The inspect tool: the report of a real run, the station report, and the classification of
//! reads.

mod common;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use common::{BINARY, Running, configuration, null_configuration};
use serde_json::{Value, json};
use telos_system_core::inspect::reads_of_command;
use telos_system_core::process::command;
use telos_system_core::telemetry::STEPS;
use telos_system_core::tools::{claude, codex};

const TASK: &str = "Find the word on the page and post it.";
const WAIT: Duration = Duration::from_secs(60);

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

/// The JSON summary of the one prompt in `records`.
fn summary(records: &Path) -> Value {
    let report: Value =
        serde_json::from_str(&inspect(&[records.to_str().unwrap(), "--json"])).unwrap();
    report[0].clone()
}

/// One station's row of one pass of the station report.
fn station<'a>(summary: &'a Value, pass: &str, name: &str) -> &'a Value {
    summary["line"][pass]["stations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["station"] == name)
        .unwrap_or_else(|| panic!("no station {name} in pass {pass}"))
}

/// A null run with the `threshold` gate: the null decide says done after one work order, the
/// gate refuses done with no accepted statement, and the loop ends blocked after the refusals.
fn threshold_gate() -> Value {
    configuration(
        &[("confidence_gate", "threshold")],
        "none",
        "gpt-6-sol",
        "medium",
        120.0,
    )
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
    let actions = codex::actions(&line);
    assert_eq!(actions.len(), 1);
    assert_eq!(
        (actions[0].tool.as_str(), actions[0].reference.as_str()),
        ("shell", "cat note.txt")
    );
    assert_eq!(
        (actions[0].exit_code, actions[0].output.as_deref()),
        (Some(0), Some("hello\n"))
    );
}

#[test]
fn the_session_file_of_a_codex_run_gives_its_token_counts_whole() {
    let dir = tempfile::tempdir().unwrap();
    let day = dir.path().join("2026/09/29");
    std::fs::create_dir_all(&day).unwrap();
    let thread = "01a0ee98-7be1-78e1-9c8a-5c396d8c3506";
    let file = day.join(format!("rollout-2026-09-29T19-15-25-{thread}.jsonl"));
    std::fs::write(
        &file,
        concat!(
            r#"{"type":"session_meta","payload":{"id":"01a0ee98-7be1-78e1-9c8a-5c396d8c3506"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":40,"cache_write_input_tokens":0,"output_tokens":10,"reasoning_output_tokens":4,"total_tokens":110}}}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":250,"cached_input_tokens":90,"cache_write_input_tokens":0,"output_tokens":25,"reasoning_output_tokens":9,"total_tokens":275}}}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#,
            "\n",
        ),
    )
    .unwrap();
    assert_eq!(codex::find_rollout(dir.path(), thread), Some(file.clone()));
    assert_eq!(codex::find_rollout(dir.path(), "another-thread"), None);
    let usage = codex::rollout_usage(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        (
            usage.input_tokens,
            usage.cached_input_tokens,
            usage.output_tokens,
            usage.reasoning_tokens,
            usage.total_tokens()
        ),
        (250, 90, 25, 9, 275)
    );
}

#[test]
fn the_session_files_of_a_claude_run_are_its_own_and_its_subagents() {
    let dir = tempfile::tempdir().unwrap();
    let session = "05f912ef-ee5f-4390-8ab8-58eca02dceda";
    let project = dir.path().join("-workspace");
    let subagents = project.join(session).join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    let main = project.join(format!("{session}.jsonl"));
    let subagent = subagents.join("agent-a33ac038573dd04f6.jsonl");
    std::fs::write(&main, "").unwrap();
    std::fs::write(&subagent, "").unwrap();
    std::fs::write(subagents.join("agent-a33ac038573dd04f6.meta.json"), "{}").unwrap();
    assert_eq!(
        claude::find_session(dir.path(), session),
        vec![main, subagent]
    );
}

#[test]
fn the_session_files_of_a_claude_run_count_each_message_once_at_its_last_line() {
    let main = concat!(
        r#"{"type":"user","message":{"role":"user","content":"Find the word."}}"#,
        "\n",
        r#"{"type":"assistant","message":{"id":"msg_1","content":[{"type":"thinking"}],"usage":{"input_tokens":2,"cache_read_input_tokens":100,"cache_creation_input_tokens":20,"output_tokens":7,"output_tokens_details":{"thinking_tokens":3}}}}"#,
        "\n",
        r#"{"type":"assistant","message":{"id":"msg_1","content":[{"type":"tool_use"}],"usage":{"input_tokens":2,"cache_read_input_tokens":100,"cache_creation_input_tokens":20,"output_tokens":40,"output_tokens_details":{"thinking_tokens":12}}}}"#,
        "\n",
        r#"{"type":"assistant","message":{"id":"msg_2","content":[{"type":"text"}],"usage":{"input_tokens":1,"cache_read_input_tokens":150,"cache_creation_input_tokens":0,"output_tokens":10,"output_tokens_details":{"thinking_tokens":0}}}}"#,
        "\n",
    );
    let subagent = concat!(
        r#"{"type":"assistant","message":{"id":"msg_3","content":[{"type":"text"}],"usage":{"input_tokens":3,"cache_read_input_tokens":0,"cache_creation_input_tokens":50,"output_tokens":5,"output_tokens_details":{"thinking_tokens":0}}}}"#,
        "\n",
    );
    let usage = claude::session_usage(&[main.to_string(), subagent.to_string()]).unwrap();
    assert_eq!(
        (
            usage.input_tokens,
            usage.cached_input_tokens,
            usage.cache_write_tokens,
            usage.output_tokens,
            usage.reasoning_tokens,
            usage.total_tokens()
        ),
        (326, 250, 70, 55, 12, 381)
    );
}

#[test]
fn a_claude_tool_use_names_the_file_it_read() {
    let event = json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "name": "Read", "input": {"file_path": "/workspace/notes.md"}}]}});
    let actions = claude::actions(&event);
    assert_eq!(
        (actions[0].tool.as_str(), actions[0].reference.as_str()),
        ("Read", "/workspace/notes.md")
    );
}

#[test]
fn the_station_report_lists_the_twelve_steps_then_the_agent_with_seconds_and_tokens() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, WAIT);
    let stations = summary(&running.records_file)["line"]["1"]["stations"].clone();
    let names: Vec<&str> = stations
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["station"].as_str().unwrap())
        .collect();
    let expected: Vec<&str> = STEPS.iter().copied().chain(["agent"]).collect();
    assert_eq!(names, expected);
    for s in stations.as_array().unwrap() {
        assert!(s["seconds"].is_number() && s["tokens"].is_number(), "{s}");
    }
}

#[test]
fn in_and_out_count_what_a_station_read_and_made() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, WAIT);
    let summary = summary(&running.records_file);
    // Pass 1: the prompt is the one input; it becomes one record, one part, one operation, one
    // applied statement. No agent ran: the brief offered nothing, and nothing was done.
    let ingest = station(&summary, "1", "ingest");
    assert_eq!(
        (&ingest["in"], &ingest["out"], &ingest["scrap"]),
        (&json!(1), &json!(1), &json!(0))
    );
    let commit = station(&summary, "1", "truth_commit");
    assert_eq!(
        (&commit["in"], &commit["out"], &commit["scrap"]),
        (&json!(1), &json!(1), &json!(0))
    );
    let agent = station(&summary, "1", "agent");
    assert_eq!(
        (&agent["form"], &agent["in"], &agent["out"]),
        (&json!("none"), &json!(0), &json!(0))
    );
}

#[test]
fn used_counts_what_the_next_station_took_of_a_stations_output() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, WAIT);
    let summary = summary(&running.records_file);
    // Pass 1: the null select keeps the one retrieved item; the commit applies the one proposed
    // operation; the null decision cites none of the one current statement; the null brief
    // offers no file, so nothing shows what the agent opened.
    assert_eq!(
        station(&summary, "1", "context_retrieve")["used"],
        json!({"count": 1, "of": 1})
    );
    assert_eq!(
        station(&summary, "1", "truth_judgment")["used"],
        json!({"count": 1, "of": 1})
    );
    assert_eq!(
        station(&summary, "1", "decide")["used"],
        json!({"count": 0, "of": 1})
    );
    assert!(station(&summary, "1", "context_assemble")["used"].is_null());
    assert!(station(&summary, "1", "ingest")["used"].is_null());
}

#[test]
fn the_most_lines_name_the_station_that_stands_out_in_the_pass() {
    let mut running = Running::start(&threshold_gate(), "http://127.0.0.1:9", "local");
    running.run(TASK, WAIT);
    let summary = summary(&running.records_file);
    // Pass 2: the gate refuses the null decision's "done", the one scrap of the pass.
    let pass = &summary["line"]["2"];
    assert_eq!(
        pass["most_scrap"],
        json!({"station": "confidence_gate", "value": 1, "share": 1.0})
    );
    let seconds = &pass["most_seconds"];
    assert!(STEPS.contains(&seconds["station"].as_str().unwrap()) || seconds["station"] == "agent");
    let share = seconds["share"].as_f64().unwrap();
    assert!(share > 0.0 && share <= 1.0, "{share}");
    assert!(pass["most_tokens"].is_null(), "no model call, so no tokens");
    let report = inspect(&[running.records_file.to_str().unwrap()]);
    assert!(report.contains("most scrap: confidence_gate 1 (100% of what it read)"));
    assert!(report.contains("most seconds: "));
}

#[test]
fn the_station_table_follows_each_pass_summary_in_the_text_report() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, WAIT);
    let report = inspect(&[running.records_file.to_str().unwrap()]);
    let pass_1 = report.find("Pass 1").unwrap();
    let pass_2 = report.find("Pass 2").unwrap();
    let first = &report[pass_1..pass_2];
    let steps = first.find("  step ").unwrap();
    let stations = first.find("  station ").unwrap();
    let most = first.find("  most seconds: ").unwrap();
    assert!(steps < stations && stations < most);
    assert!(first[stations..].contains("\n  agent "));
}

#[test]
fn the_json_report_has_a_stations_array_per_pass_with_the_three_most() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, WAIT);
    let summary = summary(&running.records_file);
    let passes: Vec<&String> = summary["passes"].as_object().unwrap().keys().collect();
    let lines: Vec<&String> = summary["line"].as_object().unwrap().keys().collect();
    assert_eq!(lines, passes);
    let fields = [
        "form", "in", "out", "scrap", "seconds", "station", "tokens", "used",
    ];
    for (_, pass) in summary["line"].as_object().unwrap() {
        for key in ["stations", "most_seconds", "most_tokens", "most_scrap"] {
            assert!(pass.get(key).is_some(), "{key}");
        }
        for s in pass["stations"].as_array().unwrap() {
            let mut keys: Vec<&String> = s.as_object().unwrap().keys().collect();
            keys.sort();
            assert_eq!(keys, fields);
        }
    }
}
