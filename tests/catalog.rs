//! The catalog command, and the configuration checks at start.

mod common;

use std::process::Command;

use common::{BINARY, configuration};
use serde_json::Value;
use telos_system_core::contract;

fn catalog() -> Value {
    let output = Command::new(BINARY).arg("catalog").output().unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn the_catalog_command_prints_a_valid_system_catalog() {
    assert_eq!(contract::validate("system_catalog", &catalog()), Ok(()));
}

#[test]
fn each_of_the_twelve_steps_is_a_slot_with_a_null_form_and_one_standard_form() {
    let catalog = catalog();
    let slots = catalog["slots"].as_array().unwrap();
    let names: Vec<&str> = slots.iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "capture",
            "ingest",
            "interpret",
            "retain",
            "truth_evidence",
            "truth_judgment",
            "truth_commit",
            "decide",
            "confidence_gate",
            "context_retrieve",
            "context_select",
            "context_assemble",
        ]
    );
    for slot in slots {
        let forms = slot["forms"].as_array().unwrap();
        let null = forms
            .iter()
            .find(|f| f["name"] == "null_form")
            .expect("a null_form");
        assert_eq!(null["standard"], false);
        assert_eq!(forms.iter().filter(|f| f["standard"] == true).count(), 1);
    }
}

#[test]
fn the_first_agent_value_runs_no_agent() {
    assert_eq!(catalog()["controls"]["agent_harness"][0]["name"], "none");
}

fn start_with(config: &Value) -> (i32, String) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.json");
    std::fs::write(&path, config.to_string()).unwrap();
    std::fs::create_dir(root.path().join("t")).unwrap();
    std::fs::create_dir(root.path().join("w")).unwrap();
    let output = Command::new(BINARY)
        .arg("serve")
        .arg("--config")
        .arg(&path)
        .arg("--telemetry-dir")
        .arg(root.path().join("t"))
        .arg("--workspace-dir")
        .arg(root.path().join("w"))
        .args([
            "--environment-url",
            "http://127.0.0.1:9",
            "--key",
            "k",
            "--commit",
            "c",
        ])
        .output()
        .unwrap();
    assert!(!root.path().join("t/records.jsonl").exists());
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn a_model_form_with_no_agent_tool_does_not_start() {
    let (code, error) = start_with(&configuration(
        &[("decide", "model")],
        "none",
        "gpt-6-sol",
        "medium",
        120.0,
    ));
    assert_eq!(code, 2);
    assert!(error.contains("decide"), "{error}");
}

#[test]
fn a_model_the_agent_tool_does_not_reach_does_not_start() {
    let (code, error) = start_with(&configuration(
        &[],
        "codex-cli",
        "claude-opus-5-5",
        "medium",
        120.0,
    ));
    assert_eq!(code, 2);
    assert!(error.contains("claude-opus-5-5"), "{error}");
}
