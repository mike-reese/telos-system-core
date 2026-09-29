//! Live tests: real model calls through the logged-in agent tools.
//! Run with `cargo test --test live -- --ignored`.

mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use common::{Environment, Running, configuration, standard_forms, steps, terminal};
use serde_json::json;
use telos_system_core::inspect::{prompt_summary, read_records, views};
use telos_system_core::model::{CLAUDE, ModelClient};
use telos_system_core::steps::decide::{check_decision, decide_prompt};
use telos_system_core::telemetry::MODEL_STEPS;

const TASK: &str = "The environment shows a word. Post that word to it as it asks. The task is done when \
the environment replies that the word is correct.";

#[test]
#[ignore = "calls a model through the logged-in codex-cli"]
fn every_standard_form_with_codex_posts_the_word_and_ends_done() {
    let environment = Environment::start();
    let config = configuration(&standard_forms(), "codex-cli", "gpt-6-sol", "low", 1500.0);
    let mut running = Running::start(&config, &environment.url, "container");
    let records = running.run(TASK, Duration::from_secs(1600));
    assert_eq!(
        terminal(&records)["status"],
        "completed",
        "{}",
        terminal(&records)
    );
    assert!(
        environment
            .posts
            .lock()
            .unwrap()
            .contains(&json!({"word": "kestrel"}))
    );
    let called: HashSet<&str> = steps(&records)
        .iter()
        .filter(|s| !s["calls"].as_array().unwrap().is_empty())
        .map(|s| s["step"].as_str().unwrap())
        .collect();
    assert_eq!(called, MODEL_STEPS.iter().copied().collect());
    for step in steps(&records) {
        for call in step["calls"].as_array().unwrap() {
            assert!(call["usage"]["total_tokens"].as_u64().unwrap() > 0);
        }
    }
    assert!(
        records
            .iter()
            .any(|r| r["event"] == "exchange" && r["payload"]["method"] == "POST")
    );
    let summary = prompt_summary(&views(&read_records(&running.records_file).unwrap())[0]);
    assert!(
        summary["work_orders"][0]["environment_requests"]
            .as_u64()
            .unwrap()
            > 0
    );
}

#[test]
#[ignore = "calls a model through the logged-in claude-code"]
fn a_claude_code_reply_passes_the_decision_check_through_the_real_cli() {
    let scratch = tempfile::tempdir().unwrap();
    let client = Arc::new(ModelClient {
        agent_harness: CLAUDE.into(),
        model_id: "claude-sonnet-5".into(),
        reasoning_effort: "low".into(),
        scratch_root: scratch.path().to_path_buf(),
        sandbox: "local".into(),
    });
    let prompt = decide_prompt(
        "Post the word shown by the page.",
        "[S-0001 v1 · request · accepted] The owner requests: post the word.",
        "",
        600.0,
    );
    let known: HashSet<String> = ["S-0001".to_string()].into();
    let mut calls = vec![];
    let decision = client
        .ask_checked(
            &prompt,
            |reply| check_decision(reply, &known),
            &|| Ok(300.0),
            &mut calls,
        )
        .unwrap();
    assert!(["work", "done", "blocked"].contains(&decision.route.as_str()));
    let last = calls.last().unwrap();
    assert!(last.error.is_none());
    assert!(last.usage.total_tokens() > 0);
}
