//! The outer loop of one prompt. One pass runs every step once, in order.
//!
//! A pass: capture the exchanges of the last work order, ingest the new inputs, interpret them,
//! retain them, revise the Truth, decide, check the decision, and, for a work order, build the
//! brief and run the agent. The agent's result and the captured exchanges start the next pass.
//! The loop has no pass limit: it ends at done, at blocked, at the time limit, or at a failure.

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use serde_json::{Value, json};

use crate::agent::Action;
use crate::composition::System;
use crate::errors::{LoopEnd, Result};
use crate::steps::{OrderSummary, PromptState};
use crate::telemetry::StepContext;
use crate::values::{Decision, Input, WorkOrder, WorkResult};

pub const KNOWLEDGE_DIR: &str = "knowledge";

/// The steps of one pass, each run inside the recorder.
struct Pass<'s> {
    system: &'s System,
    key: String,
    pass: i64,
    work_order_id: Option<String>,
    /// What the step that ran last read and produced.
    last_read: Value,
    last_produced: Value,
}

impl<'s> Pass<'s> {
    fn step<T>(
        &mut self,
        name: &str,
        run: impl FnOnce(&mut StepContext) -> Result<T>,
    ) -> Result<T> {
        self.system.deadline.check()?;
        let mut context = StepContext::new(
            &self.key,
            self.pass,
            self.work_order_id.clone(),
            self.system.deadline.clone(),
        );
        let result = self
            .system
            .recorder
            .step(name, self.system.form(name), &mut context, run);
        self.last_read = context.read;
        self.last_produced = context.produced;
        result
    }
}

/// Run the loop for one prompt until it ends. The terminal record is its last word.
pub fn run_prompt(system: &System, task: &str, key: &str) -> (String, String) {
    let recorder = &system.recorder;
    recorder.begin(key);
    system.deadline.start();
    let mut state = PromptState::new(task, key);
    recorder.event(
        "prompt_started",
        json!({
            "task": task, "commit": system.commit, "environment_url": system.environment_url,
            "agent_url": system.agent_url(), "forms": system.form_names,
            "controls": system.configuration["controls"], "limits": system.configuration["limits"],
        }),
    );
    let mut inputs = vec![Input::Prompt(task.to_string())];
    let mut pass = 0;
    let end = loop {
        pass += 1;
        recorder.measure("passes", pass as f64);
        let mut run = Pass {
            system,
            key: key.to_string(),
            pass,
            work_order_id: None,
            last_read: json!({}),
            last_produced: json!({}),
        };
        match one_pass(system, &mut state, &mut run, inputs) {
            Ok(next) => inputs = next,
            Err(end) => break end,
        }
    };
    let mut detail = end.detail.clone();
    if let Err(error) = system
        .store
        .copy_to(&system.telemetry_dir.join(KNOWLEDGE_DIR))
    {
        detail = format!("{detail}; the store was not copied: {error}");
    }
    let mut ended = json!({
        "status": end.status.as_str(), "stop_reason": end.stop_reason, "detail": detail,
        "passes": pass, "work_orders": state.orders.len(),
    });
    if let (Value::Object(target), Value::Object(totals)) = (&mut ended, recorder.totals()) {
        target.extend(totals);
    }
    recorder.event("prompt_ended", ended);
    recorder.terminal(end.status.as_str(), &end.stop_reason, &detail);
    (end.status.as_str().to_string(), end.stop_reason)
}

fn count(system: &System, name: &'static str, by: u64) {
    if by > 0 {
        let value = system.counts.lock().unwrap().add(name, by);
        system.recorder.measure(name, value as f64);
    }
}

/// One pass. It returns the inputs of the next pass.
fn one_pass(
    system: &System,
    state: &mut PromptState,
    run: &mut Pass,
    inputs: Vec<Input>,
) -> Result<Vec<Input>> {
    let recorder = &system.recorder;
    let forms = &system.forms;
    let exchanges = run.step("capture", |cx| forms.capture.run(cx))?;
    for exchange in &exchanges {
        recorder.event("exchange", exchange.summary());
    }
    count(system, "captured_exchanges", exchanges.len() as u64);
    let mut inputs = inputs;
    inputs.extend(exchanges.into_iter().map(Input::Exchange));
    let records = run.step("ingest", |cx| forms.ingest.run(cx, &inputs))?;
    let components = run.step("interpret", |cx| forms.interpret.run(cx, &records))?;
    let left_out = run.last_read["not_interpreted"]
        .as_array()
        .map_or(0, Vec::len);
    count(system, "records_not_interpreted", left_out as u64);
    run.step("retain", |cx| forms.retain.run(cx, &records, &components))?;
    recorder.measure("knowledge_records", system.store.knowledge_size()? as f64);
    let truth = system.store.current_statements()?;
    let evidence = run.step("truth_evidence", |cx| {
        forms.truth_evidence.run(cx, &components, &truth)
    })?;
    let operations = run.step("truth_judgment", |cx| {
        forms.truth_judgment.run(cx, &components, &evidence)
    })?;
    run.step("truth_commit", |cx| {
        forms.truth_commit.run(cx, &operations, &components)
    })?;
    count(
        system,
        "operations_rejected",
        run.last_produced["rejected"].as_array().map_or(0, Vec::len) as u64,
    );
    count(
        system,
        "operations_downgraded",
        run.last_produced["downgraded"].as_u64().unwrap_or(0),
    );
    let truth = system.store.current_statements()?;
    recorder.measure("truth_statements", truth.len() as f64);
    let decision = run.step("decide", |cx| forms.decide.run(cx, state, &truth))?;
    let threshold = system.threshold();
    let checked = run.step("confidence_gate", |cx| {
        forms
            .confidence_gate
            .run(cx, decision, &truth, state, threshold)
    })?;
    if run.last_produced["changed"] == true {
        count(system, "gate_interventions", 1);
    }
    let reason = || {
        checked
            .note
            .clone()
            .unwrap_or_else(|| checked.reason.join(", "))
    };
    match checked.route.as_str() {
        "done" => return Err(LoopEnd::completed("done", reason())),
        "blocked" => return Err(LoopEnd::stopped("blocked", reason())),
        _ => {}
    }
    let order = issue(system, state, run, &checked)?;
    let candidates = run.step("context_retrieve", |cx| {
        forms.context_retrieve.run(cx, &order, &truth)
    })?;
    let selection = run.step("context_select", |cx| {
        forms.context_select.run(cx, &order, candidates)
    })?;
    let url = system.agent_url();
    let brief = run.step("context_assemble", |cx| {
        forms.context_assemble.run(cx, &order, &selection, &url)
    })?;
    work(system, state, run, &order, brief)
}

/// Number the work order, make its directory, and keep it in the store.
fn issue(
    system: &System,
    state: &mut PromptState,
    run: &mut Pass,
    decision: &Decision,
) -> Result<WorkOrder> {
    let number = {
        let mut orders = system.work_orders.lock().unwrap();
        *orders += 1;
        *orders
    };
    let directory: PathBuf = system.workspace_dir.join(format!("{number:04}"));
    fs::create_dir(&directory)
        .map_err(|e| LoopEnd::failed("error", format!("{}: {e}", directory.display())))?;
    let order = WorkOrder {
        work_order_id: system.ids.next('W'),
        goal: decision.goal.clone().unwrap_or_default(),
        done_condition: decision.done_condition.clone(),
        action_class: decision.action_class.clone(),
        confidence: decision.confidence,
        reason: decision.reason.clone(),
        constraints: decision.constraints.clone(),
        directory: directory.display().to_string(),
    };
    system
        .store
        .add_work_order(&order, &state.prompt_key, run.pass)?;
    system
        .store
        .commit(&format!("Work order {}", order.work_order_id))?;
    run.work_order_id = Some(order.work_order_id.clone());
    system
        .forms
        .capture
        .label(Some(order.work_order_id.clone()));
    let mut payload = serde_json::to_value(&order).unwrap();
    payload["pass"] = run.pass.into();
    system.recorder.event("work_order", payload);
    system.recorder.measure("work_orders", number as f64);
    state.orders.push(OrderSummary {
        work_order_id: order.work_order_id.clone(),
        goal: order.goal.clone(),
        action_class: order.action_class.clone(),
        stop_reason: None,
    });
    Ok(order)
}

/// The inner loop: the agent does the work order. Its result is the next pass's input.
fn work(
    system: &System,
    state: &mut PromptState,
    run: &mut Pass,
    order: &WorkOrder,
    brief: crate::values::Brief,
) -> Result<Vec<Input>> {
    let recorder = &system.recorder;
    let directory = PathBuf::from(&order.directory);
    for (relative, text) in &brief.files {
        let path = directory.join(relative);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&path, text)
            .map_err(|e| LoopEnd::failed("error", format!("{}: {e}", path.display())))?;
    }
    system
        .store
        .set_brief(&order.work_order_id, &brief.text, brief.tokens())?;
    recorder.measure("brief_tokens", brief.tokens() as f64);
    recorder.measure("brief_items", brief.items.len() as f64);
    recorder.event(
        "brief",
        json!({"pass": run.pass, "work_order_id": order.work_order_id, "text": brief.text,
               "files": brief.files.iter().map(|(p, _)| p).collect::<Vec<_>>(),
               "items": brief.items, "tokens": brief.tokens()}),
    );
    let mut lines = 0_i64;
    let mut store_error: Option<LoopEnd> = None;
    let mut on_line = |line: &str| {
        lines += 1;
        if let Err(error) =
            system
                .store
                .add_session_event(&order.work_order_id, lines, &system.agent.name, line)
        {
            store_error.get_or_insert(error);
        }
    };
    let mut on_action = |action: &Action| {
        let n = system.counts.lock().unwrap().add("agent_actions", 1);
        let mut payload = serde_json::to_value(action).unwrap();
        payload["work_order_id"] = order.work_order_id.clone().into();
        payload["n"] = n.into();
        recorder.event("agent_action", payload);
        recorder.measure("agent_actions", n as f64);
    };
    let left = system.deadline.check()?;
    let started = Instant::now();
    let result = system
        .agent
        .run(&brief.text, &directory, left, &mut on_line, &mut on_action);
    let seconds = started.elapsed().as_secs_f64();
    if let Some(error) = store_error {
        return Err(error);
    }
    system.store.commit(&format!(
        "The session of {}: {lines} events",
        order.work_order_id
    ))?;
    recorder.agent_done(&result.usage, seconds);
    recorder.event(
        "agent_ended",
        json!({
            "pass": run.pass, "work_order_id": order.work_order_id, "agent": system.agent.name,
            "stop_reason": result.stop_reason, "exit_code": result.exit_code, "actions": result.actions,
            "session_lines": lines, "duration_ms": (seconds * 1_000_000.0).round() / 1000.0,
            "usage": result.usage.to_json(), "final_message": result.final_message,
            "stderr_tail": result.stderr_tail,
        }),
    );
    if let Some(last) = state.orders.last_mut() {
        last.stop_reason = Some(result.stop_reason.clone());
    }
    match result.stop_reason.as_str() {
        "tool_error" => {
            return Err(LoopEnd::failed(
                "agent_error",
                format!("exit {:?}: {}", result.exit_code, result.stderr_tail),
            ));
        }
        "time_limit" => {
            return Err(LoopEnd::stopped(
                "time_limit",
                "the time limit passed while the agent worked",
            ));
        }
        _ => {}
    }
    Ok(vec![Input::WorkResult(WorkResult {
        work_order_id: order.work_order_id.clone(),
        final_message: result.final_message,
        stop_reason: result.stop_reason,
        directory: directory.display().to_string(),
    })])
}
