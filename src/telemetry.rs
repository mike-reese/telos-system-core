//! The recorder: the one writer of the records, on stdout.
//!
//! Every line is the contract's record: `contract_version`, `seq`, `time`, `event`, and a
//! payload, checked against the contract's schemas before it is written. The process does not
//! know where its stdout goes, and nothing else in it writes there: logs go to stderr, and every
//! process it starts gets its own stdout. The events and the measurements are types
//! (`events.rs`). Each step call begins with one `step_started` record and ends with one `step`
//! record: what the step read, what it produced, its model calls with their exact prompts and
//! replies, and its time. The
//! measurements carry running totals: tokens and seconds by step and in total, and the counts
//! of the loop. Before each terminal the recorder writes the four core measurements.

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Value, json};

use crate::composition::Deadline;
use crate::contract;
use crate::errors::{LoopEnd, Result};
use crate::events::{AGENT, CORE, Event, Measure, StepRecord, StepStarted};
use crate::model::{ModelCall, Usage};
use crate::store::Station;
use crate::values::now;

pub use crate::events::{MODEL_STEPS, STEPS, measurements};

/// What one step call knows of its surroundings, and what it reports back.
pub struct StepContext {
    /// The step: the station of every store call the step makes.
    pub step: &'static str,
    pub prompt_id: String,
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
        step: &'static str,
        prompt_id: &str,
        pass: i64,
        work_order_id: Option<String>,
        deadline: Arc<Deadline>,
    ) -> Self {
        StepContext {
            step,
            prompt_id: prompt_id.to_string(),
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

    /// The station of the step's store calls.
    pub fn station(&self) -> Station {
        Station::new(
            self.step,
            &self.prompt_id,
            self.pass,
            self.work_order_id.clone(),
        )
    }
}

struct Totals {
    loop_usage: Usage,
    agent_usage: Usage,
    step_tokens: HashMap<&'static str, u64>,
    seconds: HashMap<&'static str, f64>,
}

struct Writer {
    out: Box<dyn Write + Send>,
    seq: u64,
}

/// It writes each record at the moment the event happens.
pub struct Recorder {
    writer: Mutex<Writer>,
    totals: Mutex<Totals>,
    prompt_id: Mutex<String>,
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

impl Recorder {
    /// The recorder of the process: its records go to stdout.
    pub fn stdout() -> Recorder {
        Recorder::to(Box::new(std::io::stdout()))
    }

    /// A recorder that writes to `out`, for a test that runs the loop in its own process.
    pub fn to(out: Box<dyn Write + Send>) -> Recorder {
        Recorder {
            writer: Mutex::new(Writer { out, seq: 0 }),
            totals: Mutex::new(Totals {
                loop_usage: Usage::default(),
                agent_usage: Usage::default(),
                step_tokens: HashMap::new(),
                seconds: HashMap::new(),
            }),
            prompt_id: Mutex::new(String::new()),
        }
    }

    /// One line: the envelope, checked against the contract, written and flushed.
    fn write(&self, event: &str, payload: Value) {
        let mut writer = self.writer.lock().unwrap();
        let record = json!({
            "contract_version": contract::version(),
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
            .out
            .write_all(line.as_bytes())
            .and_then(|()| writer.out.flush())
            .expect("stdout takes the record");
        writer.seq += 1;
    }

    pub fn ready(&self) {
        self.write("ready", json!({}));
    }

    pub fn begin(&self, prompt_id: &str) {
        *self.prompt_id.lock().unwrap() = prompt_id.to_string();
    }

    pub fn prompt_id(&self) -> String {
        self.prompt_id.lock().unwrap().clone()
    }

    /// One event of the vocabulary.
    pub fn emit(&self, event: Event) {
        let value = serde_json::to_value(event).expect("an event serializes");
        let name = value["event"].as_str().expect("a tagged event").to_string();
        self.write(&name, value["payload"].clone());
    }

    pub fn measure(&self, measure: Measure, value: f64) {
        self.write(
            "measurement",
            json!({"name": measure.name(), "value": value, "of": null}),
        );
    }

    /// Run one step: its `step_started` record, the step, and its `step` record, also when the
    /// step ends the loop.
    pub fn step<T>(
        &self,
        step: &'static str,
        form: &str,
        context: &mut StepContext,
        run: impl FnOnce(&mut StepContext) -> Result<T>,
    ) -> Result<T> {
        self.emit(Event::StepStarted(StepStarted {
            prompt_id: self.prompt_id(),
            pass: context.pass,
            step: step.to_string(),
            form: form.to_string(),
            work_order_id: context.work_order_id.clone(),
        }));
        let started = Instant::now();
        let result = run(context);
        let seconds = started.elapsed().as_secs_f64();
        let error = result.as_ref().err().map(|end: &LoopEnd| end.to_string());
        self.record_step(step, form, context, seconds, error);
        result
    }

    fn record_step(
        &self,
        step: &'static str,
        form: &str,
        context: &StepContext,
        seconds: f64,
        error: Option<String>,
    ) {
        let mut usage = Usage::default();
        for call in &context.calls {
            usage.add(&call.usage);
        }
        self.emit(Event::Step(StepRecord {
            prompt_id: self.prompt_id(),
            pass: context.pass,
            step: step.to_string(),
            form: form.to_string(),
            work_order_id: context.work_order_id.clone(),
            duration_ms: round3(seconds * 1000.0),
            usage: usage.to_json(),
            read: context.read.clone(),
            produced: context.produced.clone(),
            calls: context.calls.iter().map(ModelCall::to_json).collect(),
            error,
        }));
        let mut totals = self.totals.lock().unwrap();
        let spent = totals.seconds.entry(step).or_insert(0.0);
        *spent += seconds;
        let spent = *spent;
        let mut measures = vec![(Measure::StepSeconds(step), round3(spent))];
        if !context.calls.is_empty() {
            totals.loop_usage.add(&usage);
            let tokens = totals.step_tokens.entry(step).or_insert(0);
            *tokens += usage.total_tokens();
            measures.push((Measure::StepTokens(step), *tokens as f64));
            measures.push((Measure::LoopTokens, totals.loop_usage.total_tokens() as f64));
            measures.extend(token_totals(&totals));
        }
        drop(totals);
        for (measure, value) in measures {
            self.measure(measure, value);
        }
    }

    pub fn agent_done(&self, usage: &Usage, seconds: f64) {
        let mut totals = self.totals.lock().unwrap();
        totals.agent_usage.add(usage);
        let spent = totals.seconds.entry(AGENT).or_insert(0.0);
        *spent += seconds;
        let mut measures = vec![
            (Measure::StepSeconds(AGENT), round3(*spent)),
            (
                Measure::AgentTokens,
                totals.agent_usage.total_tokens() as f64,
            ),
        ];
        measures.extend(token_totals(&totals));
        drop(totals);
        for (measure, value) in measures {
            self.measure(measure, value);
        }
    }

    /// The totals of the process so far, for the end of a prompt: every token by kind, the
    /// tokens of the loop and of the agent, and the seconds by step.
    pub fn totals(&self) -> (Value, u64, u64, Value) {
        let totals = self.totals.lock().unwrap();
        let mut all = totals.loop_usage;
        all.add(&totals.agent_usage);
        let mut seconds: Vec<(&&str, &f64)> = totals.seconds.iter().collect();
        seconds.sort_by(|a, b| a.0.cmp(b.0));
        let seconds: serde_json::Map<String, Value> = seconds
            .into_iter()
            .map(|(k, v)| (k.to_string(), json!(round3(*v))))
            .collect();
        (
            all.to_json(),
            totals.loop_usage.total_tokens(),
            totals.agent_usage.total_tokens(),
            Value::Object(seconds),
        )
    }

    /// The four core measurements, written before every terminal: the tokens of the process so
    /// far, and the seconds since the prompt was submitted.
    fn core(&self, elapsed_s: f64) {
        let totals = self.totals.lock().unwrap();
        let mut values: Vec<(Measure, f64)> = token_totals(&totals)
            .into_iter()
            .filter(|(m, _)| CORE.contains(m))
            .collect();
        drop(totals);
        values.push((Measure::ElapsedS, round3(elapsed_s)));
        for (measure, value) in values {
            self.measure(measure, value);
        }
    }

    /// The end of a prompt's loop: the core measurements, then the terminal. The terminal says
    /// how the loop ended: its status and its detail.
    pub fn terminal(&self, status: &str, stop_reason: &str, detail: &str, elapsed_s: f64) {
        self.core(elapsed_s);
        self.write(
            "terminal",
            json!({
                "status": status,
                "completed": null,
                "detail": {"prompt_id": self.prompt_id(), "stop_reason": stop_reason, "detail": detail},
            }),
        );
    }
}

fn token_totals(totals: &Totals) -> Vec<(Measure, f64)> {
    let mut all = totals.loop_usage;
    all.add(&totals.agent_usage);
    let values = all.to_json();
    [
        Measure::TotalTokens,
        Measure::InputTokens,
        Measure::CachedInputTokens,
        Measure::OutputTokens,
        Measure::ReasoningTokens,
    ]
    .into_iter()
    .map(|m| (m, values[m.name()].as_f64().unwrap_or(0.0)))
    .collect()
}
