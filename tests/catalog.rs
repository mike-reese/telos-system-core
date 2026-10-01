//! The catalog command, and the configuration checks at start.

mod common;

use std::process::Stdio;

use common::{BINARY, configuration};
use serde_json::Value;
use telos_system_core::contract;
use telos_system_core::process::command;

fn catalog() -> Value {
    let output = command(BINARY)
        .arg("catalog")
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn the_catalog_command_prints_a_valid_system_catalog() {
    assert_eq!(contract::validate("system_catalog", &catalog()), Ok(()));
}

#[test]
fn the_twelve_steps_the_agent_tools_and_the_agent_browser_are_fourteen_slots_each_with_a_null_and_a_standard_form()
 {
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
            "agent_tools",
            "agent_browser",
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
fn the_catalog_declares_the_four_views() {
    let names: Vec<String> = catalog()["views"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["loop", "knowledge", "browser", "passes"]);
}

#[test]
fn the_first_agent_value_runs_no_agent() {
    assert_eq!(catalog()["controls"]["agent_harness"][0]["name"], "none");
}

fn start_with(config: &Value) -> (i32, String) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.json");
    std::fs::write(&path, config.to_string()).unwrap();
    std::fs::create_dir(root.path().join("w")).unwrap();
    let output = command(BINARY)
        .arg("serve")
        .arg("--config")
        .arg(&path)
        .arg("--workspace-dir")
        .arg(root.path().join("w"))
        .arg("--data-dir")
        .arg(root.path().join("d"))
        .args(["--environment-url", "http://127.0.0.1:9"])
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    // A configuration that does not build writes no record.
    assert!(output.stdout.is_empty());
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
