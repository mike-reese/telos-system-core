//! The steps of the outer loop. Each step is a trait; each form of a step implements it.
//!
//! A form's first argument is the `StepContext`: the form reads the time left from it, appends
//! its model calls to it, and says there what it read and what it produced. A form never writes
//! a record.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::Value;

use crate::errors::Result;
use crate::telemetry::StepContext;
use crate::values::{
    Brief, Candidate, Component, Decision, Input, Record, Selection, Statement, WorkOrder,
};

pub mod context;
pub mod decide;
pub mod ingest;
pub mod interpret;
pub mod retain;
pub mod truth;

pub use decide::{OrderSummary, PromptState};

/// The ids of one process: R records, C components, S statements, W work orders.
#[derive(Default)]
pub struct Ids {
    counters: Mutex<HashMap<char, u64>>,
}

impl Ids {
    pub fn next(&self, prefix: char) -> String {
        let mut counters = self.counters.lock().unwrap();
        let count = counters.entry(prefix).or_insert(0);
        *count += 1;
        format!("{prefix}-{count:04}")
    }
}

pub trait Ingest: Send + Sync {
    fn run(&self, cx: &mut StepContext, inputs: &[Input]) -> Result<Vec<Record>>;
}

pub trait Interpret: Send + Sync {
    fn run(&self, cx: &mut StepContext, records: &[Record]) -> Result<Vec<Component>>;
}

pub trait Retain: Send + Sync {
    fn run(&self, cx: &mut StepContext, records: &[Record], components: &[Component])
    -> Result<()>;
}

pub trait TruthEvidence: Send + Sync {
    fn run(
        &self,
        cx: &mut StepContext,
        components: &[Component],
        truth: &[Statement],
    ) -> Result<Vec<Statement>>;
}

pub trait TruthJudgment: Send + Sync {
    fn run(
        &self,
        cx: &mut StepContext,
        components: &[Component],
        evidence: &[Statement],
    ) -> Result<Vec<Value>>;
}

pub trait TruthCommit: Send + Sync {
    fn run(
        &self,
        cx: &mut StepContext,
        operations: &[Value],
        components: &[Component],
    ) -> Result<Vec<Statement>>;
}

pub trait Decide: Send + Sync {
    fn run(
        &self,
        cx: &mut StepContext,
        state: &PromptState,
        truth: &[Statement],
    ) -> Result<Decision>;
}

pub trait Gate: Send + Sync {
    fn run(
        &self,
        cx: &mut StepContext,
        decision: Decision,
        truth: &[Statement],
        state: &mut PromptState,
        threshold: f64,
    ) -> Result<Decision>;
}

pub trait Retrieve: Send + Sync {
    fn run(
        &self,
        cx: &mut StepContext,
        order: &WorkOrder,
        truth: &[Statement],
    ) -> Result<Vec<Candidate>>;
}

pub trait Select: Send + Sync {
    fn run(
        &self,
        cx: &mut StepContext,
        order: &WorkOrder,
        candidates: Vec<Candidate>,
    ) -> Result<Selection>;
}

pub trait Assemble: Send + Sync {
    fn run(
        &self,
        cx: &mut StepContext,
        order: &WorkOrder,
        selection: &Selection,
        url: &str,
    ) -> Result<Brief>;
}

/// The ids of a list of statements.
pub fn statement_ids(statements: &[Statement]) -> Vec<String> {
    statements.iter().map(|s| s.statement_id.clone()).collect()
}
