//! The outer loop of one prompt. One pass runs every step once, in order.
//!
//! A pass: capture the exchanges of the last work order, ingest the new inputs, interpret them,
//! retain them, revise the Truth, decide, check the decision, and, for a work order, build the
//! brief and run the agent. The agent's result and the captured exchanges start the next pass.
//! The loop has no pass limit: it ends at done, at blocked, at the time limit, or at a failure.
//!
//! A work order is data: a row in the store, with its brief. The brief's text and its files are
//! kept under the data directory, one directory per work order. The agent works in the one
//! workspace, the same for every work order. While it works, the slot `agent_tools` may serve it
//! tools on the store; the records it adds with them join the next pass at `interpret`. The slot
//! `agent_browser` may open one browser before the first pass, serve the agent its browser tool
//! in each work order, and close the browser before the prompt's last records.
//!
//! The loop's own store calls, outside any step, have the station `loop`: the work order row, the
//! brief, the session lines, the two Truth reads between steps, and the knowledge count.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Value, json};

use crate::agent::Action;
use crate::composition::{BRIEFS_DIR, System};
use crate::errors::{LoopEnd, Result};
use crate::events::{
    AgentActionRecord, AgentEnded, AgentStarted, BriefRecord, Event, Measure, PromptEnded,
    PromptStarted, WorkOrderRecord,
};
use crate::knowledge::{ToolServer, WorkContext};
use crate::steps::{OrderSummary, PromptState};
use crate::store::{LOOP, Station};
use crate::telemetry::StepContext;
use crate::values::{Decision, Input, Record, WorkOrder, WorkResult};

/// The brief's text, in its work order's brief directory.
pub const BRIEF_FILE: &str = "BRIEF.md";

/// What starts a pass: the inputs ingest turns into records, and the records the agent added
/// with its tools in the last work order, which are stored already.
#[derive(Debug, Clone, Default)]
pub struct Arrivals {
    pub inputs: Vec<Input>,
    pub added: Vec<Record>,
}

/// The steps of one pass, each run inside the recorder.
struct Pass<'s> {
    system: &'s System,
    prompt_id: String,
    pass: i64,
    work_order_id: Option<String>,
    /// What the step that ran last read and produced.
    last_read: Value,
    last_produced: Value,
}

impl<'s> Pass<'s> {
    /// The station of a store call the loop makes outside any step.
    fn station(&self) -> Station {
        Station::new(LOOP, &self.prompt_id, self.pass, self.work_order_id.clone())
    }

    fn step<T>(
        &mut self,
        name: &'static str,
        run: impl FnOnce(&mut StepContext) -> Result<T>,
    ) -> Result<T> {
        self.system.deadline.check()?;
        let mut context = StepContext::new(
            name,
            &self.prompt_id,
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
pub fn run_prompt(system: &System, task: &str, prompt_id: &str) -> (String, String) {
    let recorder = &system.recorder;
    recorder.begin(prompt_id);
    system.deadline.start();
    let mut state = PromptState::new(task, prompt_id);
    recorder.emit(Event::PromptStarted(PromptStarted {
        prompt_id: prompt_id.to_string(),
        task: task.to_string(),
        environment_url: system.environment_url.clone(),
        agent_url: system.agent_url(),
        forms: json!(system.form_names),
        controls: system.configuration["controls"].clone(),
        limits: system.configuration["limits"].clone(),
    }));
    let mut arrivals = Arrivals {
        inputs: vec![Input::Prompt(task.to_string())],
        added: vec![],
    };
    let mut pass = 0;
    let end = match system.forms.agent_browser.open() {
        Err(error) => LoopEnd::failed(
            "browser_error",
            format!("the browser did not start: {error}"),
        ),
        Ok(()) => loop {
            pass += 1;
            recorder.measure(Measure::Passes, pass as f64);
            match run_pass(system, &mut state, pass, arrivals) {
                Ok(next) => arrivals = next,
                Err(end) => break end,
            }
        },
    };
    // The browser's last frame comes before the prompt's end and its terminal.
    system.forms.agent_browser.close();
    let elapsed_s = system.deadline.elapsed();
    let (tokens, loop_tokens, agent_tokens, seconds) = recorder.totals();
    recorder.emit(Event::PromptEnded(PromptEnded {
        prompt_id: prompt_id.to_string(),
        status: end.status.as_str().to_string(),
        stop_reason: end.stop_reason.clone(),
        detail: end.detail.clone(),
        passes: pass,
        work_orders: state.orders.len(),
        elapsed_s: (elapsed_s * 1000.0).round() / 1000.0,
        tokens,
        loop_tokens,
        agent_tokens,
        seconds,
    }));
    recorder.terminal(
        end.status.as_str(),
        &end.stop_reason,
        &end.detail,
        elapsed_s,
    );
    (end.status.as_str().to_string(), end.stop_reason)
}

fn count(system: &System, measure: Measure, by: u64) {
    if by > 0 {
        let value = system.counts.lock().unwrap().add(measure, by);
        system.recorder.measure(measure, value as f64);
    }
}

/// One pass of the prompt in `state`, numbered `pass`. It returns what starts the next pass, or
/// how the loop ended.
pub fn run_pass(
    system: &System,
    state: &mut PromptState,
    pass: i64,
    arrivals: Arrivals,
) -> Result<Arrivals> {
    let mut run = Pass {
        system,
        prompt_id: state.prompt_id.clone(),
        pass,
        work_order_id: None,
        last_read: json!({}),
        last_produced: json!({}),
    };
    one_pass(system, state, &mut run, arrivals)
}

fn one_pass(
    system: &System,
    state: &mut PromptState,
    run: &mut Pass,
    arrivals: Arrivals,
) -> Result<Arrivals> {
    let recorder = &system.recorder;
    let forms = &system.forms;
    let Arrivals { inputs, added } = arrivals;
    let exchanges = run.step("capture", |cx| forms.capture.run(cx))?;
    for exchange in &exchanges {
        recorder.emit(Event::Exchange(exchange.record(&run.prompt_id)));
    }
    count(system, Measure::CapturedExchanges, exchanges.len() as u64);
    let mut inputs = inputs;
    inputs.extend(exchanges.into_iter().map(Input::Exchange));
    let records = run.step("ingest", |cx| forms.ingest.run(cx, &inputs))?;
    // The records the agent added are stored already: interpret reads them with the records
    // ingest made, and retain stores only the ones ingest made.
    let mut interpreted = records.clone();
    interpreted.extend(added);
    let components = run.step("interpret", |cx| forms.interpret.run(cx, &interpreted))?;
    run.step("retain", |cx| forms.retain.run(cx, &records, &components))?;
    recorder.measure(
        Measure::KnowledgeRecords,
        system.store.knowledge_size(&run.station())? as f64,
    );
    let truth = system.store.current_statements(&run.station())?;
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
        Measure::OperationsRejected,
        run.last_produced["rejected"].as_array().map_or(0, Vec::len) as u64,
    );
    count(
        system,
        Measure::OperationsDowngraded,
        run.last_produced["downgraded"].as_u64().unwrap_or(0),
    );
    let truth = system.store.current_statements(&run.station())?;
    recorder.measure(Measure::TruthStatements, truth.len() as f64);
    let decision = run.step("decide", |cx| forms.decide.run(cx, state, &truth))?;
    let threshold = system.threshold();
    let checked = run.step("confidence_gate", |cx| {
        forms
            .confidence_gate
            .run(cx, decision, &truth, state, threshold)
    })?;
    if run.last_produced["changed"] == true {
        count(system, Measure::GateInterventions, 1);
    }
    let reason = || {
        checked
            .note
            .clone()
            .unwrap_or_else(|| checked.reason.join(", "))
    };
    match checked.route.as_str() {
        "done" => return Err(LoopEnd::completed("done", reason())),
        "blocked" => return Err(LoopEnd::truncated("blocked", reason())),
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

/// Keep the work order in the store, with the directory its brief will be kept in.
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
    let work_order_id = system.ids.next('W');
    let brief_dir: PathBuf = system.data_dir.join(BRIEFS_DIR).join(&work_order_id);
    fs::create_dir_all(&brief_dir)
        .map_err(|e| LoopEnd::failed("error", format!("{}: {e}", brief_dir.display())))?;
    let order = WorkOrder {
        work_order_id,
        goal: decision.goal.clone().unwrap_or_default(),
        done_condition: decision.done_condition.clone(),
        action_class: decision.action_class.clone(),
        confidence: decision.confidence,
        reason: decision.reason.clone(),
        constraints: decision.constraints.clone(),
        brief_dir: brief_dir.display().to_string(),
    };
    run.work_order_id = Some(order.work_order_id.clone());
    system.store.add_work_order(&order, &run.station())?;
    system
        .store
        .commit(&format!("Work order {}", order.work_order_id))?;
    system
        .forms
        .capture
        .label(Some(order.work_order_id.clone()));
    system.recorder.emit(Event::WorkOrder(WorkOrderRecord {
        prompt_id: run.prompt_id.clone(),
        pass: run.pass,
        order: order.clone(),
        working_directory: system.workspace_dir.display().to_string(),
    }));
    system.recorder.measure(Measure::WorkOrders, number as f64);
    state.orders.push(OrderSummary {
        work_order_id: order.work_order_id.clone(),
        goal: order.goal.clone(),
        action_class: order.action_class.clone(),
        stop_reason: None,
    });
    Ok(order)
}

fn write_file(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(path, text).map_err(|e| LoopEnd::failed("error", format!("{}: {e}", path.display())))
}

/// The inner loop: the agent does the work order, with the tools `agent_tools` serves it. Its
/// result and the records it added start the next pass.
fn work(
    system: &System,
    state: &mut PromptState,
    run: &mut Pass,
    order: &WorkOrder,
    brief: crate::values::Brief,
) -> Result<Arrivals> {
    let recorder = &system.recorder;
    let brief_dir = PathBuf::from(&order.brief_dir);
    write_file(&brief_dir.join(BRIEF_FILE), &brief.text)?;
    for (relative, text) in &brief.files {
        write_file(&brief_dir.join(relative), text)?;
    }
    let station = run.station();
    system
        .store
        .set_brief(&order.work_order_id, &brief.text, brief.tokens(), &station)?;
    recorder.measure(Measure::BriefTokens, brief.tokens() as f64);
    recorder.measure(Measure::BriefItems, brief.items.len() as f64);
    recorder.emit(Event::Brief(BriefRecord {
        prompt_id: run.prompt_id.clone(),
        pass: run.pass,
        work_order_id: order.work_order_id.clone(),
        text: brief.text.clone(),
        files: brief.files.iter().map(|(p, _)| p.clone()).collect(),
        items: brief.items.clone(),
        tokens: brief.tokens(),
    }));
    let mut lines = 0_i64;
    let mut store_error: Option<LoopEnd> = None;
    let mut on_line = |line: &str| {
        lines += 1;
        if let Err(error) = system.store.add_session_event(
            &order.work_order_id,
            lines,
            &system.agent.name,
            line,
            &station,
        ) {
            store_error.get_or_insert(error);
        }
    };
    let mut on_action = |action: &Action| {
        let n = system.counts.lock().unwrap().add(Measure::AgentActions, 1);
        recorder.emit(Event::AgentAction(AgentActionRecord {
            prompt_id: run.prompt_id.clone(),
            pass: run.pass,
            work_order_id: order.work_order_id.clone(),
            n,
            action: action.clone(),
        }));
        recorder.measure(Measure::AgentActions, n as f64);
    };
    let left = system.deadline.check()?;
    let session_id = Arc::new(Mutex::new(None));
    let context = WorkContext {
        prompt_id: run.prompt_id.clone(),
        pass: run.pass,
        work_order_id: order.work_order_id.clone(),
        session_id: session_id.clone(),
    };
    let knowledge = system
        .forms
        .agent_tools
        .serve(context.clone())
        .map_err(|e| LoopEnd::failed("tool_error", format!("the tool server: {e}")))?;
    let browser = system
        .forms
        .agent_browser
        .serve(context)
        .map_err(|e| LoopEnd::failed("tool_error", format!("the browser tool server: {e}")))?;
    let mut tools = vec![];
    tools.extend(knowledge.as_ref().map(ToolServer::command));
    tools.extend(browser.as_ref().map(ToolServer::command));
    let mut on_session = |id: &str| *session_id.lock().unwrap() = Some(id.to_string());
    recorder.emit(Event::AgentStarted(AgentStarted {
        prompt_id: run.prompt_id.clone(),
        pass: run.pass,
        work_order_id: order.work_order_id.clone(),
        agent: system.agent.name.clone(),
    }));
    let started = Instant::now();
    let result = system.agent.run(
        &brief.text,
        &system.workspace_dir,
        &brief_dir,
        left,
        &tools,
        &mut on_line,
        &mut on_action,
        &mut on_session,
    );
    let seconds = started.elapsed().as_secs_f64();
    let added = knowledge
        .map(|server| server.stop().added())
        .unwrap_or_default();
    if let Some(server) = browser {
        server.stop();
    }
    if let Some(error) = store_error {
        return Err(error);
    }
    system.store.commit(&format!(
        "The session of {}: {lines} events",
        order.work_order_id
    ))?;
    recorder.agent_done(&result.usage, seconds);
    recorder.emit(Event::AgentEnded(AgentEnded {
        prompt_id: run.prompt_id.clone(),
        pass: run.pass,
        work_order_id: order.work_order_id.clone(),
        agent: system.agent.name.clone(),
        session_id: result.session_id.clone(),
        stop_reason: result.stop_reason.clone(),
        exit_code: result.exit_code,
        actions: result.actions,
        session_lines: lines,
        duration_ms: (seconds * 1_000_000.0).round() / 1000.0,
        usage: result.usage.to_json(),
        final_message: result.final_message.clone(),
        stderr: result.stderr.clone(),
        session_file: result.session_file.clone(),
    }));
    if let Some(last) = state.orders.last_mut() {
        last.stop_reason = Some(result.stop_reason.clone());
    }
    match result.stop_reason.as_str() {
        "tool_error" => {
            return Err(LoopEnd::failed(
                "agent_error",
                format!("exit {:?}: {}", result.exit_code, result.stderr),
            ));
        }
        "time_limit" => {
            return Err(LoopEnd::truncated(
                "time_limit",
                "the time limit passed while the agent worked",
            ));
        }
        _ => {}
    }
    Ok(Arrivals {
        inputs: vec![Input::WorkResult(WorkResult {
            work_order_id: order.work_order_id.clone(),
            final_message: result.final_message,
            stop_reason: result.stop_reason,
            directory: system.workspace_dir.display().to_string(),
        })],
        added,
    })
}
