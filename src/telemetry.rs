//! The recorder: the one writer of the records file.
//!
//! Every line is the contract's record: `contract_version`, `key`, `seq`, `time`, `event`, and
//! a payload, checked against the contract's schemas before it is written. Each step call
//! becomes one `step` record: what the step read, what it produced, its model calls with their
//! exact prompts and replies, and its time. Each agent tool call becomes one `agent_action`
//! record, and each captured exchange one `exchange` record. The measurements carry running
//! totals: tokens and seconds by step and in total, and the counts of the loop.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Value, json};

use crate::composition::Deadline;
use crate::contract;
use crate::errors::{LoopEnd, Result};
use crate::model::{ModelCall, Usage};
use crate::values::now;

pub const RECORDS_FILE: &str = "records.jsonl";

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

const TOKEN_TOTALS: &[&str] = &[
    "total_tokens",
    "input_tokens",
    "cached_input_tokens",
    "output_tokens",
    "reasoning_tokens",
];
const COUNTS: &[(&str, &str)] = &[
    ("passes", "Passes of the outer loop."),
    ("work_orders", "Work orders given to the agent."),
    ("knowledge_records", "Records kept in Knowledge."),
    ("truth_statements", "Current statements in the Truth."),
    (
        "captured_exchanges",
        "Exchanges with the environment the proxy recorded.",
    ),
    (
        "agent_actions",
        "Tool calls, messages, and reasoning notes of the agent.",
    ),
    (
        "operations_rejected",
        "Truth operations the commit refused.",
    ),
    (
        "operations_downgraded",
        "Truth operations the commit wrote as asserted, not accepted.",
    ),
    (
        "gate_interventions",
        "Decisions the confidence gate changed.",
    ),
    (
        "records_not_interpreted",
        "Records left out of interpretation by its budget.",
    ),
    ("brief_items", "Items in the latest brief."),
];

/// The measurements the catalog declares, with their roles.
pub fn measurements() -> Vec<Value> {
    let mut declared = vec![
        json!({"name": "total_tokens", "description": "Every model token so far.", "role": "cost"}),
        json!({"name": "input_tokens", "description": "Input tokens so far, cached ones included.", "role": "cost"}),
        json!({"name": "cached_input_tokens", "description": "Input tokens read from a cache so far.", "role": "cost"}),
        json!({"name": "output_tokens", "description": "Output tokens so far.", "role": "cost"}),
        json!({"name": "reasoning_tokens", "description": "Reasoning tokens so far, part of output.", "role": "cost"}),
        json!({"name": "loop_tokens", "description": "Tokens of the outer loop's model calls so far.", "role": "cost"}),
        json!({"name": "agent_tokens", "description": "Tokens of the agent so far.", "role": "cost"}),
        json!({"name": "brief_tokens", "description": "Estimated tokens of the latest brief.", "role": "cost"}),
    ];
    for step in MODEL_STEPS {
        declared.push(json!({"name": format!("{step}_tokens"),
            "description": format!("Tokens of the {step} step so far."), "role": "cost"}));
    }
    for step in STEPS.iter().chain(std::iter::once(&AGENT)) {
        declared.push(json!({"name": format!("{step}_seconds"),
            "description": format!("Seconds in the {step} step so far."), "role": "cost"}));
    }
    for (name, description) in COUNTS {
        declared.push(json!({"name": name, "description": description, "role": "count"}));
    }
    declared
}

/// What one step call knows of its surroundings, and what it reports back.
pub struct StepContext {
    pub prompt_key: String,
    pub pass: i64,
    pub work_order_id: Option<String>,
    pub deadline: Arc<Deadline>,
    pub calls: Vec<ModelCall>,
    /// What the step read: ids and counts.
    pub read: Value,
    /// What the step made: ids and counts.
    pub produced: Value,
}

impl StepContext {
    pub fn new(
        prompt_key: &str,
        pass: i64,
        work_order_id: Option<String>,
        deadline: Arc<Deadline>,
    ) -> Self {
        StepContext {
            prompt_key: prompt_key.to_string(),
            pass,
            work_order_id,
            deadline,
            calls: vec![],
            read: json!({}),
            produced: json!({}),
        }
    }

    /// The time left, or the end of the loop when none is left.
    pub fn time_left(&self) -> Result<f64> {
        self.deadline.check()
    }
}

struct Totals {
    loop_usage: Usage,
    agent_usage: Usage,
    step_tokens: HashMap<String, u64>,
    seconds: HashMap<String, f64>,
}

struct Writer {
    file: File,
    seq: u64,
}

/// It writes each record at the moment the event happens.
pub struct Recorder {
    key: String,
    path: PathBuf,
    writer: Mutex<Writer>,
    totals: Mutex<Totals>,
    prompt_key: Mutex<String>,
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

impl Recorder {
    pub fn open(telemetry_dir: &Path, key: &str) -> std::io::Result<Recorder> {
        let path = telemetry_dir.join(RECORDS_FILE);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Recorder {
            key: key.to_string(),
            path,
            writer: Mutex::new(Writer { file, seq: 0 }),
            totals: Mutex::new(Totals {
                loop_usage: Usage::default(),
                agent_usage: Usage::default(),
                step_tokens: HashMap::new(),
                seconds: HashMap::new(),
            }),
            prompt_key: Mutex::new(String::new()),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// One line: the envelope, checked against the contract, appended and flushed.
    fn write(&self, event: &str, payload: Value) {
        let mut writer = self.writer.lock().unwrap();
        let record = json!({
            "contract_version": contract::version(),
            "key": self.key,
            "seq": writer.seq,
            "time": now(),
            "event": event,
            "payload": payload,
        });
        if let Err(problem) = contract::validate("record", &record) {
            panic!("a record that does not validate: {problem}");
        }
        let mut line = record.to_string();
        line.push('\n');
        writer
            .file
            .write_all(line.as_bytes())
            .expect("the records file is writable");
        writer.file.flush().expect("the records file is writable");
        writer.seq += 1;
    }

    pub fn ready(&self) {
        self.write("ready", json!({}));
    }

    pub fn begin(&self, prompt_key: &str) {
        *self.prompt_key.lock().unwrap() = prompt_key.to_string();
    }

    fn prompt_key(&self) -> String {
        self.prompt_key.lock().unwrap().clone()
    }

    pub fn event(&self, name: &str, payload: Value) {
        let mut full = json!({"prompt_key": self.prompt_key()});
        if let (Value::Object(target), Value::Object(source)) = (&mut full, payload) {
            target.extend(source);
        }
        self.write(name, full);
    }

    pub fn measure(&self, name: &str, value: f64) {
        self.write(
            "measurement",
            json!({"name": name, "value": value, "of": null}),
        );
    }

    /// Run one step and write its record, also when the step ends the loop.
    pub fn step<T>(
        &self,
        step: &str,
        form: &str,
        context: &mut StepContext,
        run: impl FnOnce(&mut StepContext) -> Result<T>,
    ) -> Result<T> {
        let started = Instant::now();
        let result = run(context);
        let seconds = started.elapsed().as_secs_f64();
        let error = result.as_ref().err().map(|end: &LoopEnd| end.to_string());
        self.record_step(step, form, context, seconds, error);
        result
    }

    fn record_step(
        &self,
        step: &str,
        form: &str,
        context: &StepContext,
        seconds: f64,
        error: Option<String>,
    ) {
        let mut usage = Usage::default();
        for call in &context.calls {
            usage.add(&call.usage);
        }
        self.write(
            "step",
            json!({
                "prompt_key": self.prompt_key(),
                "pass": context.pass,
                "step": step,
                "form": form,
                "work_order_id": context.work_order_id,
                "duration_ms": round3(seconds * 1000.0),
                "usage": usage.to_json(),
                "read": context.read,
                "produced": context.produced,
                "calls": context.calls.iter().map(ModelCall::to_json).collect::<Vec<_>>(),
                "error": error,
            }),
        );
        let mut totals = self.totals.lock().unwrap();
        let spent = totals.seconds.entry(step.to_string()).or_insert(0.0);
        *spent += seconds;
        let spent = *spent;
        let mut measures = vec![(format!("{step}_seconds"), round3(spent))];
        if !context.calls.is_empty() {
            totals.loop_usage.add(&usage);
            let tokens = totals.step_tokens.entry(step.to_string()).or_insert(0);
            *tokens += usage.total_tokens();
            measures.push((format!("{step}_tokens"), *tokens as f64));
            measures.push((
                "loop_tokens".into(),
                totals.loop_usage.total_tokens() as f64,
            ));
            measures.extend(token_totals(&totals));
        }
        drop(totals);
        for (name, value) in measures {
            self.measure(&name, value);
        }
    }

    pub fn agent_done(&self, usage: &Usage, seconds: f64) {
        let mut totals = self.totals.lock().unwrap();
        totals.agent_usage.add(usage);
        let spent = totals.seconds.entry(AGENT.to_string()).or_insert(0.0);
        *spent += seconds;
        let mut measures = vec![
            (format!("{AGENT}_seconds"), round3(*spent)),
            (
                "agent_tokens".to_string(),
                totals.agent_usage.total_tokens() as f64,
            ),
        ];
        measures.extend(token_totals(&totals));
        drop(totals);
        for (name, value) in measures {
            self.measure(&name, value);
        }
    }

    /// The totals of the process so far, for the end of a prompt.
    pub fn totals(&self) -> Value {
        let totals = self.totals.lock().unwrap();
        let mut all = totals.loop_usage;
        all.add(&totals.agent_usage);
        let mut seconds: Vec<(&String, &f64)> = totals.seconds.iter().collect();
        seconds.sort_by(|a, b| a.0.cmp(b.0));
        json!({
            "tokens": all.to_json(),
            "loop_tokens": totals.loop_usage.total_tokens(),
            "agent_tokens": totals.agent_usage.total_tokens(),
            "seconds": seconds.into_iter().map(|(k, v)| (k.clone(), json!(round3(*v))))
                .collect::<serde_json::Map<_, _>>(),
        })
    }

    pub fn terminal(&self, status: &str, stop_reason: &str, detail: &str) {
        self.write(
            "terminal",
            json!({
                "status": status,
                "completed": null,
                "score": null,
                "detail": {"prompt_key": self.prompt_key(), "stop_reason": stop_reason, "detail": detail},
            }),
        );
    }
}

fn token_totals(totals: &Totals) -> Vec<(String, f64)> {
    let mut all = totals.loop_usage;
    all.add(&totals.agent_usage);
    let values = all.to_json();
    TOKEN_TOTALS
        .iter()
        .map(|name| (name.to_string(), values[*name].as_f64().unwrap_or(0.0)))
        .collect()
}
