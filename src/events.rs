//! The telemetry vocabulary: every event and every measurement the system writes, as types.
//!
//! An event name, a payload field, or a measurement name exists only here. The recorder takes an
//! `Event` or a `Measure`, never a string, so a name that is not declared does not compile. The
//! catalog's measurements come from `Measure::all`, and `vocabulary()` is the whole vocabulary as
//! one JSON document: `telemetry.schema.json` at the root of the repository is that document, and
//! a test fails when the two differ. A change to the vocabulary is a change to that file.

use schemars::{JsonSchema, schema_for};
use serde::Serialize;
use serde_json::{Value, json};

use crate::agent::Action;
use crate::values::WorkOrder;

/// The steps, in the order of one pass. The agent is the inner loop.
pub const STEPS: &[&str] = &[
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
];
/// The steps whose standard form calls a model.
pub const MODEL_STEPS: &[&str] = &[
    "interpret",
    "truth_evidence",
    "truth_judgment",
    "decide",
    "context_retrieve",
    "context_select",
];
pub const AGENT: &str = "agent";

/// A measurement: a name the catalog declares, with its description and its role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Measure {
    TotalTokens,
    InputTokens,
    CachedInputTokens,
    OutputTokens,
    ReasoningTokens,
    ElapsedS,
    LoopTokens,
    AgentTokens,
    BriefTokens,
    /// The tokens of one model step: a name of `MODEL_STEPS`.
    StepTokens(&'static str),
    /// The seconds of one step, or of the agent: a name of `STEPS`, or `AGENT`.
    StepSeconds(&'static str),
    Passes,
    WorkOrders,
    KnowledgeRecords,
    TruthStatements,
    CapturedExchanges,
    AgentActions,
    OperationsRejected,
    OperationsDowngraded,
    GateInterventions,
    BriefItems,
}

use Measure::*;

/// The four measurements every system writes, named by the contract.
pub const CORE: [Measure; 4] = [TotalTokens, InputTokens, OutputTokens, ElapsedS];

const FIXED: &[(Measure, &str, &str, &str)] = &[
    (
        TotalTokens,
        "total_tokens",
        "Every model token so far.",
        "cost",
    ),
    (
        InputTokens,
        "input_tokens",
        "Input tokens so far, cached ones included.",
        "cost",
    ),
    (
        CachedInputTokens,
        "cached_input_tokens",
        "Input tokens read from a cache so far.",
        "cost",
    ),
    (
        OutputTokens,
        "output_tokens",
        "Output tokens so far.",
        "cost",
    ),
    (
        ReasoningTokens,
        "reasoning_tokens",
        "Reasoning tokens so far, part of output.",
        "cost",
    ),
    (
        ElapsedS,
        "elapsed_s",
        "Seconds from the submission of the prompt to now.",
        "cost",
    ),
    (
        LoopTokens,
        "loop_tokens",
        "Tokens of the outer loop's model calls so far.",
        "cost",
    ),
    (
        AgentTokens,
        "agent_tokens",
        "Tokens of the agent so far.",
        "cost",
    ),
    (
        BriefTokens,
        "brief_tokens",
        "Estimated tokens of the latest brief.",
        "cost",
    ),
    (Passes, "passes", "Passes of the outer loop.", "count"),
    (
        WorkOrders,
        "work_orders",
        "Work orders given to the agent.",
        "count",
    ),
    (
        KnowledgeRecords,
        "knowledge_records",
        "Records kept in Knowledge.",
        "count",
    ),
    (
        TruthStatements,
        "truth_statements",
        "Current statements in the Truth.",
        "count",
    ),
    (
        CapturedExchanges,
        "captured_exchanges",
        "Exchanges with the environment the proxy recorded.",
        "count",
    ),
    (
        AgentActions,
        "agent_actions",
        "Tool calls, messages, and reasoning notes of the agent.",
        "count",
    ),
    (
        OperationsRejected,
        "operations_rejected",
        "Truth operations the commit refused.",
        "count",
    ),
    (
        OperationsDowngraded,
        "operations_downgraded",
        "Truth operations the commit wrote as asserted, not accepted.",
        "count",
    ),
    (
        GateInterventions,
        "gate_interventions",
        "Decisions the confidence gate changed.",
        "count",
    ),
    (
        BriefItems,
        "brief_items",
        "Items in the latest brief.",
        "count",
    ),
];

impl Measure {
    /// Every measurement the system writes, in the catalog's order.
    pub fn all() -> Vec<Measure> {
        let mut all: Vec<Measure> = FIXED[..9].iter().map(|(m, ..)| *m).collect();
        all.extend(MODEL_STEPS.iter().map(|s| StepTokens(s)));
        all.extend(STEPS.iter().chain([AGENT].iter()).map(|s| StepSeconds(s)));
        all.extend(FIXED[9..].iter().map(|(m, ..)| *m));
        all
    }

    pub fn name(&self) -> String {
        match self {
            StepTokens(step) => {
                assert!(MODEL_STEPS.contains(step), "no model step {step}");
                format!("{step}_tokens")
            }
            StepSeconds(step) => {
                assert!(STEPS.contains(step) || *step == AGENT, "no step {step}");
                format!("{step}_seconds")
            }
            fixed => FIXED
                .iter()
                .find(|(m, ..)| m == fixed)
                .unwrap()
                .1
                .to_string(),
        }
    }

    pub fn description(&self) -> String {
        match self {
            StepTokens(step) => format!("Tokens of the {step} step so far."),
            StepSeconds(step) => format!("Seconds in the {step} step so far."),
            fixed => FIXED
                .iter()
                .find(|(m, ..)| m == fixed)
                .unwrap()
                .2
                .to_string(),
        }
    }

    pub fn role(&self) -> &'static str {
        match self {
            StepTokens(_) | StepSeconds(_) => "cost",
            fixed => FIXED.iter().find(|(m, ..)| m == fixed).unwrap().3,
        }
    }

    /// The measurement as the catalog declares it.
    pub fn declared(&self) -> Value {
        json!({"name": self.name(), "description": self.description(), "role": self.role()})
    }
}

/// The measurements the catalog declares.
pub fn measurements() -> Vec<Value> {
    Measure::all().iter().map(Measure::declared).collect()
}

/// A prompt was accepted and its loop starts.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PromptStarted {
    pub prompt_id: String,
    pub task: String,
    pub environment_url: String,
    /// The address the agent is given: the proxy's, or the environment's own.
    pub agent_url: String,
    /// The form of each slot.
    pub forms: Value,
    pub controls: Value,
    pub limits: Value,
}

/// One request of the agent to the environment, as the proxy recorded it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ExchangeRecord {
    pub prompt_id: String,
    pub n: usize,
    pub work_order_id: Option<String>,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub content_type: String,
    pub response_chars: usize,
    pub duration_ms: f64,
}

/// A step began. Its `step` record ends it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StepStarted {
    pub prompt_id: String,
    pub pass: i64,
    pub step: String,
    pub form: String,
    pub work_order_id: Option<String>,
}

/// One step call: what it read, what it made, its model calls, and its time.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StepRecord {
    pub prompt_id: String,
    pub pass: i64,
    pub step: String,
    pub form: String,
    pub work_order_id: Option<String>,
    pub duration_ms: f64,
    pub usage: Value,
    pub read: Value,
    pub produced: Value,
    /// Each model call with its exact prompt and reply.
    pub calls: Vec<Value>,
    pub error: Option<String>,
}

/// A work order was issued.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WorkOrderRecord {
    pub prompt_id: String,
    pub pass: i64,
    #[serde(flatten)]
    pub order: WorkOrder,
    /// Where the agent works: the one workspace.
    pub working_directory: String,
}

/// The brief of a work order: its text, its files, and the items it holds.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct BriefRecord {
    pub prompt_id: String,
    pub pass: i64,
    pub work_order_id: String,
    pub text: String,
    /// The files beside the brief, relative to the work order's brief directory.
    pub files: Vec<String>,
    pub items: Vec<String>,
    pub tokens: usize,
}

/// The agent tool starts one work order. Its `agent_ended` record ends it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct AgentStarted {
    pub prompt_id: String,
    pub pass: i64,
    pub work_order_id: String,
    pub agent: String,
}

/// One thing the agent did.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct AgentActionRecord {
    pub prompt_id: String,
    pub pass: i64,
    pub work_order_id: String,
    /// The count of actions of the process so far, this one included.
    pub n: u64,
    #[serde(flatten)]
    pub action: Action,
}

/// The agent ended one work order.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct AgentEnded {
    pub prompt_id: String,
    pub pass: i64,
    pub work_order_id: String,
    pub agent: String,
    /// The tool's own id of the session: claude's session id, or codex's thread id.
    pub session_id: Option<String>,
    pub stop_reason: String,
    pub exit_code: Option<i32>,
    pub actions: usize,
    pub session_lines: i64,
    pub duration_ms: f64,
    pub usage: Value,
    pub final_message: String,
    /// Everything the tool wrote to stderr.
    pub stderr: String,
    /// The copy of the tool's own session file beside the brief, when the tool kept one.
    pub session_file: Option<String>,
}

/// One read of the store, by the station that made it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StoreRead {
    pub prompt_id: String,
    pub pass: i64,
    /// A step, `agent` for a tool call, or `loop` for the loop between steps.
    pub station: String,
    pub work_order_id: Option<String>,
    /// The tool call that made the read, for the station `agent`.
    pub tool_call_id: Option<String>,
    pub table: String,
    /// The ids of the rows the read returned; empty for a count.
    pub ids: Vec<String>,
}

/// One write to the store, by the station that made it, with each row whole.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StoreWrite {
    pub prompt_id: String,
    pub pass: i64,
    /// A step, `agent` for a tool call, or `loop` for the loop between steps.
    pub station: String,
    pub work_order_id: Option<String>,
    /// The tool call that made the write, for the station `agent`.
    pub tool_call_id: Option<String>,
    pub table: String,
    /// `insert` or `update`.
    pub operation: String,
    /// Each row as it stands after the write, every column.
    pub rows: Vec<Value>,
}

/// A page of the agent's browser opened, navigated to another address, or closed.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct BrowserPage {
    /// The browser's own id of the page.
    pub page_id: String,
    /// `opened`, `navigated`, or `closed`.
    pub happened: String,
    pub url: String,
    /// The title the browser reported for the page at that moment.
    pub title: String,
}

/// One frame the browser painted for a page, as its screencast sent it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct BrowserFrame {
    /// The browser's own id of the page.
    pub page_id: String,
    /// The JPEG, in base64: quality 60, at most 1280×800.
    pub data: String,
    /// The frame's own metadata, as the browser sent it: the size of the device, the scroll
    /// offsets, the scale, and the time of the frame.
    pub metadata: Value,
}

/// A prompt's loop ended.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PromptEnded {
    pub prompt_id: String,
    pub status: String,
    pub stop_reason: String,
    pub detail: String,
    pub passes: i64,
    pub work_orders: usize,
    pub elapsed_s: f64,
    /// Every model token of the process, by kind.
    pub tokens: Value,
    pub loop_tokens: u64,
    pub agent_tokens: u64,
    /// Seconds by step, and of the agent.
    pub seconds: Value,
}

/// Every event the system writes besides the three the contract reserves: `ready`,
/// `measurement`, and `terminal`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(tag = "event", content = "payload", rename_all = "snake_case")]
pub enum Event {
    PromptStarted(PromptStarted),
    Exchange(ExchangeRecord),
    StepStarted(StepStarted),
    Step(StepRecord),
    WorkOrder(WorkOrderRecord),
    Brief(BriefRecord),
    AgentStarted(AgentStarted),
    AgentAction(AgentActionRecord),
    AgentEnded(AgentEnded),
    StoreRead(StoreRead),
    StoreWrite(StoreWrite),
    BrowserPage(BrowserPage),
    BrowserFrame(BrowserFrame),
    PromptEnded(PromptEnded),
}

/// The whole vocabulary as one document: the schema of every event, and every measurement.
/// `telemetry.schema.json` at the root of the repository holds it.
pub fn vocabulary() -> Value {
    json!({
        "events": serde_json::to_value(schema_for!(Event)).unwrap(),
        "measurements": measurements(),
    })
}
