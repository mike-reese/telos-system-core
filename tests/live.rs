//! Live tests: real model calls through the logged-in agent tools.
//! Run with `cargo test --test live -- --ignored`.

mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use common::{Environment, Running, configuration, standard_forms, steps, terminal};
use serde_json::json;
use telos_system_core::agent::{Action, Agent};
use telos_system_core::inspect::{prompt_summary, read_records, views};
use telos_system_core::model::ModelClient;
use telos_system_core::steps::decide::{check_decision, decide_prompt};
use telos_system_core::telemetry::MODEL_STEPS;
use telos_system_core::tools::{AgentTool, ClaudeCode, CodexCli, Settings};

fn settings(model_id: &str) -> Settings {
    Settings {
        model_id: model_id.into(),
        reasoning_effort: "low".into(),
        sandbox: "local".into(),
    }
}

/// A work order that runs a command longer than the time left: the time limit ends it after
/// the tool's first response.
fn ended_by_the_time_limit(
    tool: Arc<dyn AgentTool>,
    model_id: &str,
) -> telos_system_core::agent::AgentRun {
    let workspace = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let agent = Agent::new(Some(tool), settings(model_id));
    agent.run(
        "Run the shell command `python3 -c 'import time; time.sleep(300)'` in this directory, in the foreground, not in the background, and wait for it to finish. Then reply with the word done.",
        workspace.path(),
        scratch.path(),
        45.0,
        None,
        &mut |_| {},
        &mut |_: &Action| {},
        &mut |_| {},
    )
}

const TASK: &str = "The environment shows a word. Post that word to it as it asks. The task is done when \
the environment replies that the word is correct.";

#[test]
#[ignore = "calls a model through the logged-in codex-cli"]
fn every_standard_form_with_codex_posts_the_word_and_ends_done() {
    let environment = Environment::start();
    let config = configuration(&standard_forms(), "codex-cli", "gpt-6-luna", "low", 1500.0);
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
        tool: Some(Arc::new(ClaudeCode)),
        settings: settings("claude-sonnet-5"),
        scratch_root: scratch.path().to_path_buf(),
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

#[test]
#[ignore = "calls a model through the logged-in claude-code"]
fn a_claude_code_work_order_the_time_limit_ended_reports_its_tokens() {
    let run = ended_by_the_time_limit(Arc::new(ClaudeCode), "claude-sonnet-5");
    assert_eq!(run.stop_reason, "time_limit", "{run:?}");
    assert!(run.usage.output_tokens > 0, "{:?}", run.usage);
}

#[test]
#[ignore = "calls a model through the logged-in codex-cli"]
fn a_codex_work_order_the_time_limit_ended_reports_its_tokens() {
    let run = ended_by_the_time_limit(Arc::new(CodexCli), "gpt-6-luna");
    assert_eq!(run.stop_reason, "time_limit", "{run:?}");
    assert!(run.usage.output_tokens > 0, "{:?}", run.usage);
}

const TOOL_TASK: &str = "Call your tool add_knowledge once, with the label `word` and the text \
`kestrel`. Then reply with the word done.";

/// A work order whose brief asks for one call of `add_knowledge`: the call is a row of
/// `tool_calls`, written through the tool server the agent tool started from its flags.
fn the_agent_adds_knowledge_through_its_tool(agent: &str, model: &str) {
    let config = configuration(&[("agent_tools", "knowledge")], agent, model, "low", 300.0);
    let mut running = Running::start(&config, "http://127.0.0.1:9", "container");
    let records = running.run(TOOL_TASK, Duration::from_secs(320));
    let added = records.iter().any(|r| {
        r["event"] == "store_write"
            && r["payload"]["table"] == "tool_calls"
            && r["payload"]["rows"][0]["tool"] == "add_knowledge"
            && r["payload"]["rows"][0]["error"].is_null()
    });
    assert!(added, "{}", terminal(&records));
}

#[test]
#[ignore = "calls a model through the logged-in codex-cli"]
fn codex_adds_knowledge_through_its_tool() {
    the_agent_adds_knowledge_through_its_tool("codex-cli", "gpt-6-luna");
}

#[test]
#[ignore = "calls a model through the logged-in claude-code"]
fn claude_adds_knowledge_through_its_tool() {
    the_agent_adds_knowledge_through_its_tool("claude-code", "claude-sonnet-5");
}
