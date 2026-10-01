//! One prompt through the running process, with every slot at `null_form` and no agent.

mod common;

use std::time::Duration;

use common::{Running, configuration, dolt_json, null_configuration, number, steps, terminal};
use telos_system_core::{contract, events, registry, telemetry};

const TASK: &str = "Find the word on the page and post it.";
const WAIT: Duration = Duration::from_secs(60);

#[test]
fn with_every_slot_at_null_the_agent_reads_the_prompt_and_nothing_else() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    let records = running.run(TASK, WAIT);
    let brief = std::fs::read_to_string(running.brief_dir("W-0001").join("BRIEF.md")).unwrap();
    assert!(brief.contains(TASK));
    assert!(brief.contains("http://127.0.0.1:9"));
    assert!(!brief.contains("What is known"));
    assert!(!brief.contains("When you finish"));
    assert_eq!(terminal(&records)["status"], "completed");
    assert_eq!(terminal(&records)["detail"]["stop_reason"], "done");
}

#[test]
fn with_the_agent_browser_at_null_no_browser_starts() {
    // With `chromium`, the browser's first page is a `browser_page` record at the prompt's start.
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    let records = running.run(TASK, WAIT);
    let browser: Vec<&str> = records
        .iter()
        .filter_map(|r| r["event"].as_str())
        .filter(|event| event.starts_with("browser_"))
        .collect();
    assert_eq!(terminal(&records)["status"], "completed");
    assert!(browser.is_empty(), "{browser:?}");
    assert!(!running.data.join("browser.sock").exists());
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
fn the_store_in_the_data_directory_holds_one_truth_revision_per_pass() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, WAIT);
    let rows = dolt_json(&running.knowledge(), "SELECT COUNT(*) AS n FROM revisions");
    assert_eq!(number(&rows["rows"][0]["n"]), 2);
}

#[test]
fn the_work_order_is_a_row_and_the_workspace_holds_nothing_of_the_system() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, WAIT);
    let rows = dolt_json(
        &running.knowledge(),
        "SELECT work_order_id, brief_dir FROM work_orders",
    );
    assert_eq!(rows["rows"][0]["work_order_id"], "W-0001");
    let brief_dir = running.brief_dir("W-0001");
    assert_eq!(
        rows["rows"][0]["brief_dir"],
        brief_dir.display().to_string()
    );
    assert_eq!(std::fs::read_dir(&running.workspace).unwrap().count(), 0);
}

#[test]
fn each_core_measurement_comes_before_the_terminal() {
    let records =
        Running::start(&null_configuration(), "http://127.0.0.1:9", "local").run(TASK, WAIT);
    let before: Vec<&str> = records
        .iter()
        .take_while(|r| r["event"] != "terminal")
        .filter(|r| r["event"] == "measurement")
        .map(|r| r["payload"]["name"].as_str().unwrap())
        .collect();
    for core in ["total_tokens", "input_tokens", "output_tokens", "elapsed_s"] {
        assert!(before.contains(&core), "no {core} before the terminal");
    }
}

#[test]
fn each_record_is_the_envelope_and_the_terminal_says_only_how_the_loop_ended() {
    let records =
        Running::start(&null_configuration(), "http://127.0.0.1:9", "local").run(TASK, WAIT);
    let envelope = ["contract_version", "event", "payload", "seq", "time"];
    for record in &records {
        let mut fields: Vec<&String> = record.as_object().unwrap().keys().collect();
        fields.sort();
        assert_eq!(fields, envelope);
    }
    let mut said: Vec<&String> = terminal(&records).as_object().unwrap().keys().collect();
    said.sort();
    assert_eq!(said, ["completed", "detail", "status"]);
}

#[test]
fn every_event_is_one_of_the_vocabulary() {
    let records =
        Running::start(&null_configuration(), "http://127.0.0.1:9", "local").run(TASK, WAIT);
    let vocabulary = events::vocabulary();
    let named = vocabulary["events"].to_string();
    for record in &records {
        let event = record["event"].as_str().unwrap();
        let reserved = ["ready", "measurement", "terminal"].contains(&event);
        assert!(
            reserved || named.contains(&format!("\"{event}\"")),
            "{event}"
        );
    }
}

#[test]
fn the_time_limit_stops_the_loop() {
    let config = configuration(&[], "none", "gpt-6-sol", "medium", 0.001);
    let records = Running::start(&config, "http://127.0.0.1:9", "local").run(TASK, WAIT);
    assert_eq!(terminal(&records)["status"], "truncated");
    assert_eq!(terminal(&records)["detail"]["stop_reason"], "time_limit");
}

#[test]
fn a_second_prompt_runs_after_the_first_and_numbers_its_work_order_on() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.run(TASK, WAIT);
    running.submit("A second task.");
    running.wait_for("terminal", 2, WAIT);
    let brief = std::fs::read_to_string(running.brief_dir("W-0002").join("BRIEF.md")).unwrap();
    assert!(brief.starts_with("A second task."));
}

#[test]
fn the_process_ends_with_exit_code_0_on_sigterm() {
    let mut running = Running::start(&null_configuration(), "http://127.0.0.1:9", "local");
    running.wait_for("ready", 1, Duration::from_secs(30));
    assert_eq!(running.stop(), Some(0));
}

#[test]
fn each_step_record_follows_a_step_started_record_of_the_same_step_and_pass() {
    let records =
        Running::start(&null_configuration(), "http://127.0.0.1:9", "local").run(TASK, WAIT);
    let marks: Vec<(&str, &str, i64)> = records
        .iter()
        .filter(|r| r["event"] == "step_started" || r["event"] == "step")
        .map(|r| {
            (
                r["event"].as_str().unwrap(),
                r["payload"]["step"].as_str().unwrap(),
                r["payload"]["pass"].as_i64().unwrap(),
            )
        })
        .collect();
    assert!(!marks.is_empty());
    let (pairs, rest) = marks.as_chunks::<2>();
    assert!(rest.is_empty(), "{marks:?}");
    for [started, ended] in pairs {
        assert_eq!((started.0, ended.0), ("step_started", "step"));
        assert_eq!((started.1, started.2), (ended.1, ended.2));
    }
}

#[test]
fn a_store_write_inside_a_step_names_that_step_as_its_station() {
    let records =
        Running::start(&null_configuration(), "http://127.0.0.1:9", "local").run(TASK, WAIT);
    let stations: Vec<&str> = records
        .iter()
        .filter(|r| r["event"] == "store_write" && r["payload"]["table"] == "statements")
        .map(|r| r["payload"]["station"].as_str().unwrap())
        .collect();
    assert!(!stations.is_empty());
    assert!(
        stations.iter().all(|s| *s == "truth_commit"),
        "{stations:?}"
    );
}

#[test]
fn the_row_of_a_work_order_is_written_by_the_loop() {
    let records =
        Running::start(&null_configuration(), "http://127.0.0.1:9", "local").run(TASK, WAIT);
    let write = records
        .iter()
        .find(|r| {
            r["event"] == "store_write"
                && r["payload"]["table"] == "work_orders"
                && r["payload"]["operation"] == "insert"
        })
        .expect("the work order's row");
    assert_eq!(write["payload"]["station"], "loop");
    assert_eq!(write["payload"]["rows"][0]["work_order_id"], "W-0001");
}
