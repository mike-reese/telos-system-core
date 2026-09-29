//! The values that pass between the steps, and the words each value may use.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::capture::Exchange;

// The principal of a record: who it comes from. The runtime sets it; a model never does.
pub const OWNER: &str = "owner";
pub const AGENT: &str = "agent";
pub const ENVIRONMENT: &str = "environment";

// The channel a record came through.
pub const SUBMISSION: &str = "submission";
pub const REPORT: &str = "report";
pub const CAPTURE: &str = "capture";

/// The kinds of an interpreted part. `unknown` is the kind of an uninterpreted record.
pub const COMPONENT_KINDS: &[&str] = &[
    "observation",
    "assertion",
    "request",
    "constraint",
    "capability",
    "artifact",
    "unknown",
];
/// The kinds and statuses of a Truth statement.
pub const STATEMENT_KINDS: &[&str] = &[
    "fact",
    "request",
    "constraint",
    "capability",
    "goal_state",
    "open_question",
];
pub const STATUSES: &[&str] = &["accepted", "asserted", "disputed", "unknown"];
/// The operations of a Truth delta.
pub const OPERATIONS: &[&str] = &["add", "supersede", "dispute", "retire"];
/// The routes of a decision, and the action classes of a work order.
pub const ROUTES: &[&str] = &["done", "work", "blocked"];
pub const ACTION_CLASSES: &[&str] = &["investigate", "irreversible"];

/// UTC, RFC 3339, with the letter Z.
pub fn now() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.6fZ")
        .to_string()
}

pub fn sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// A plain estimate: one token for each four characters.
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

/// Text cut to `width` characters, with a mark when it was cut.
pub fn short(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        text.to_string()
    } else {
        let mut cut: String = text.chars().take(width).collect();
        cut.push('…');
        cut
    }
}

/// One piece of new information, before ingest.
#[derive(Debug, Clone)]
pub enum Input {
    Prompt(String),
    WorkResult(WorkResult),
    Exchange(Exchange),
}

impl Input {
    pub fn source(&self) -> &'static str {
        match self {
            Input::Prompt(_) => "prompt",
            Input::WorkResult(_) => "work_result",
            Input::Exchange(_) => "exchange",
        }
    }

    pub fn work_order_id(&self) -> Option<String> {
        match self {
            Input::Prompt(_) => None,
            Input::WorkResult(result) => Some(result.work_order_id.clone()),
            Input::Exchange(exchange) => exchange.work_order_id.clone(),
        }
    }
}

/// How the agent ended one work order: its final message, and the directory it worked in.
#[derive(Debug, Clone, Serialize)]
pub struct WorkResult {
    pub work_order_id: String,
    pub final_message: String,
    pub stop_reason: String,
    pub directory: String,
}

/// One information record: what entered, from whom, and through which channel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Record {
    pub record_id: String,
    pub principal: Option<String>,
    pub channel: Option<String>,
    pub label: String,
    pub content: String,
    pub work_order_id: Option<String>,
    pub received_at: String,
}

/// One part of a record, as interpreted. The principal is copied from the record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Component {
    pub component_id: String,
    pub record_id: String,
    pub kind: String,
    pub text: String,
    pub principal: Option<String>,
    pub valid_until: Option<String>,
}

impl Component {
    /// True when this part counts as observed: seen by the agent or sent by the environment.
    pub fn observed(&self) -> bool {
        self.kind == "observation" || self.principal.as_deref() == Some(ENVIRONMENT)
    }

    /// True when this part may support an accepted statement.
    pub fn authoritative(&self) -> bool {
        self.observed() || self.principal.as_deref() == Some(OWNER)
    }
}

/// One version of one Truth statement.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Statement {
    pub statement_id: String,
    pub version: i64,
    pub kind: String,
    pub status: String,
    pub text: String,
    pub support: Vec<String>,
    pub observed: bool,
    pub revision: i64,
    pub valid_until: Option<String>,
    pub note: Option<String>,
}

impl Statement {
    /// One line for a prompt or a brief.
    pub fn line(&self, width: Option<usize>) -> String {
        let text = width.map_or(self.text.clone(), |w| short(&self.text, w));
        let until = self
            .valid_until
            .as_ref()
            .map(|u| format!(" · valid until {u}"))
            .unwrap_or_default();
        format!(
            "[{} v{} · {} · {}{until}] {text}",
            self.statement_id, self.version, self.kind, self.status
        )
    }
}

/// The route and, for `work`, the work order the loop will issue.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Decision {
    pub route: String,
    pub reason: Vec<String>,
    pub goal: Option<String>,
    pub done_condition: Option<String>,
    pub action_class: Option<String>,
    pub confidence: Option<f64>,
    pub constraints: Vec<String>,
    pub note: Option<String>,
}

impl Decision {
    pub fn route(route: &str) -> Self {
        Self {
            route: route.to_string(),
            ..Self::default()
        }
    }
}

/// One unit of work for the agent. The agent works in the one workspace; the brief's text and
/// files are kept in `brief_dir`, under the system's data directory.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct WorkOrder {
    pub work_order_id: String,
    pub goal: String,
    pub done_condition: Option<String>,
    pub action_class: Option<String>,
    pub confidence: Option<f64>,
    pub reason: Vec<String>,
    pub constraints: Vec<String>,
    pub brief_dir: String,
}

/// One item that might govern a work order: a statement or a Knowledge record.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Candidate {
    pub item_id: String,
    /// `statement` or `record`.
    pub kind: String,
    /// The full text: a statement's line, or a record's content.
    pub text: String,
    /// A short line: the statement line, or the record's label.
    pub label: String,
}

impl Candidate {
    pub fn tokens(&self) -> usize {
        estimate_tokens(&self.text)
    }
}

/// The items that go into the brief, and the ones that do not, with the reason.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    pub governing: Vec<Candidate>,
    pub supporting: Vec<Candidate>,
    pub excluded: Vec<(String, String)>,
    pub missing: Vec<String>,
}

impl Selection {
    pub fn items(&self) -> Vec<&Candidate> {
        self.governing
            .iter()
            .chain(self.supporting.iter())
            .collect()
    }
}

/// What the agent reads: the text, the files beside it (each path relative to the work order's
/// brief directory), and the items it holds.
#[derive(Debug, Clone, Default)]
pub struct Brief {
    pub text: String,
    pub files: Vec<(String, String)>,
    pub items: Vec<String>,
}

impl Brief {
    pub fn tokens(&self) -> usize {
        estimate_tokens(&self.text)
            + self
                .files
                .iter()
                .map(|(_, t)| estimate_tokens(t))
                .sum::<usize>()
    }
}
