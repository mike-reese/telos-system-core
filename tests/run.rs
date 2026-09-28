//! One prompt through the running process, with every slot at `null_form` and no agent.

mod common;

use std::time::Duration;

use common::{Running, configuration, dolt_json, null_configuration, steps, terminal};
use telos_system_core::{contract, registry, telemetry};

const TASK: &str = "Find the word on the page and post it.";
const WAIT: Duration = Duration::from_secs(60);

#[test]
fn with_every_slot_at_null_the_agent_reads_the_prompt_and_nothing_else() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    let records = running.run(TASK, WAIT);
    let brief = std::fs::read_to_string(running.workspace.join("0001/BRIEF.md")).unwrap();
    assert!(brief.contains(TASK));
    assert!(brief.contains("http://127.0.0.1:9"));
    assert!(!brief.contains("What is known"));
    assert!(!brief.contains("When you finish"));
    assert_eq!(terminal(&records)["status"], "completed");
    assert_eq!(terminal(&records)["detail"]["stop_reason"], "done");
}

#[test]
fn the_plain_agent_loop_is_one_work_order_in_two_passes() {
    let records =
        Running::start(&null_configuration(), "http://127.0.0.1:9", "local").run(TASK, WAIT);
    assert_eq!(
        records
            .iter()
            .filter(|r| r["event"] == "work_order")
            .count(),
        1
    );
    assert_eq!(
        steps(&records)
            .iter()
            .map(|s| s["pass"].as_i64().unwrap())
            .max(),
        Some(2)
    );
}

#[test]
fn each_pass_records_every_step_in_order() {
    let records =
        Running::start(&null_configuration(), "http://127.0.0.1:9", "local").run(TASK, WAIT);
    let first: Vec<&str> = steps(&records)
        .iter()
        .filter(|s| s["pass"] == 1)
        .map(|s| s["step"].as_str().unwrap())
        .collect();
    assert_eq!(first, telemetry::STEPS);
}

#[test]
fn ready_is_first_terminal_is_last_and_each_line_is_a_valid_record() {
    let records =
        Running::start(&null_configuration(), "http://127.0.0.1:9", "local").run(TASK, WAIT);
    assert_eq!(records[0]["event"], "ready");
    assert_eq!(records.last().unwrap()["event"], "terminal");
    for record in &records {
        assert_eq!(contract::validate("record", record), Ok(()));
    }
    let seqs: Vec<u64> = records.iter().map(|r| r["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, (0..records.len() as u64).collect::<Vec<_>>());
}

#[test]
fn every_measurement_is_declared_in_the_catalog() {
    let records =
        Running::start(&null_configuration(), "http://127.0.0.1:9", "local").run(TASK, WAIT);
    let catalog = registry::catalog();
    let declared: Vec<&str> = catalog["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    let measured: Vec<&str> = records
        .iter()
        .filter(|r| r["event"] == "measurement")
        .map(|r| r["payload"]["name"].as_str().unwrap())
        .collect();
    assert!(!measured.is_empty());
    assert!(measured.iter().all(|m| declared.contains(m)));
}

#[test]
fn the_store_is_copied_with_one_truth_revision_per_pass() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, WAIT);
    let rows = dolt_json(
        &running.telemetry.join("knowledge"),
        "SELECT COUNT(*) AS n FROM revisions",
    );
    assert_eq!(rows["rows"][0]["n"], 2);
}

#[test]
fn the_time_limit_stops_the_loop() {
    let config = configuration(&[], "none", "gpt-6-sol", "medium", 0.001);
    let records = Running::start(&config, "http://127.0.0.1:9", "local").run(TASK, WAIT);
    assert_eq!(terminal(&records)["status"], "stopped");
    assert_eq!(terminal(&records)["detail"]["stop_reason"], "time_limit");
}

#[test]
fn a_second_prompt_runs_after_the_first_and_numbers_its_work_order_on() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, WAIT);
    running.submit("A second task.");
    running.wait_for("terminal", 2, WAIT);
    let brief = std::fs::read_to_string(running.workspace.join("0002/BRIEF.md")).unwrap();
    assert!(brief.starts_with("A second task."));
}

#[test]
fn the_process_ends_with_exit_code_0_on_sigterm() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.wait_for("ready", 1, Duration::from_secs(30));
    assert_eq!(running.stop(), Some(0));
}
