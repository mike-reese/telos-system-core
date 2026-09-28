//! The ingest step: each new input becomes information records.
//!
//! `null_form` keeps each input as one raw record with no source. `envelope` gives each record a
//! principal and a channel from the runtime, never from a model: the prompt is the owner's; what
//! the agent wrote is the agent's, split into its summary and assertions, each reported
//! observation, and each capability; what the proxy recorded is the environment's.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::capture::Exchange;
use crate::errors::Result;
use crate::model::last_json_object;
use crate::steps::{Ids, Ingest};
use crate::telemetry::StepContext;
use crate::values::{
    AGENT, CAPTURE, ENVIRONMENT, Input, OWNER, REPORT, Record, SUBMISSION, WorkResult, now,
};

fn summary(records: &[Record]) -> Value {
    let mut by_principal: BTreeMap<String, usize> = BTreeMap::new();
    for record in records {
        *by_principal
            .entry(record.principal.clone().unwrap_or_else(|| "none".into()))
            .or_default() += 1;
    }
    json!({"record_ids": records.iter().map(|r| &r.record_id).collect::<Vec<_>>(), "by_principal": by_principal})
}

fn read(inputs: &[Input]) -> Value {
    json!({"inputs": inputs.iter()
        .map(|i| json!({"source": i.source(), "work_order_id": i.work_order_id()}))
        .collect::<Vec<_>>()})
}

pub fn exchange_label(exchange: &Exchange) -> String {
    let kind = if exchange.content_type.is_empty() {
        "no type"
    } else {
        &exchange.content_type
    };
    format!(
        "{} {} → {} ({kind}, {} chars)",
        exchange.method, exchange.path, exchange.status, exchange.response_chars
    )
}

pub fn exchange_content(exchange: &Exchange) -> String {
    let mut parts = vec![format!("{} {}", exchange.method, exchange.path)];
    if !exchange.request_body.is_empty() {
        parts.push(format!("request body:\n{}", exchange.request_body));
    }
    parts.push(format!("status: {}", exchange.status));
    let headers: Map<String, Value> = exchange
        .response_headers
        .iter()
        .filter(|(k, _)| {
            !["date", "server", "content-length"].contains(&k.to_ascii_lowercase().as_str())
        })
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    if !headers.is_empty() {
        parts.push(format!("headers: {}", Value::Object(headers)));
    }
    parts.push(format!("body:\n{}", exchange.response_body));
    parts.join("\n")
}

fn record(
    ids: &Ids,
    principal: Option<&str>,
    channel: Option<&str>,
    label: &str,
    content: String,
    order: Option<String>,
) -> Record {
    Record {
        record_id: ids.next('R'),
        principal: principal.map(str::to_string),
        channel: channel.map(str::to_string),
        label: label.to_string(),
        content,
        work_order_id: order,
        received_at: now(),
    }
}

/// Each input becomes one record, raw, with no source.
pub struct NullIngest {
    pub ids: Arc<Ids>,
}

impl Ingest for NullIngest {
    fn run(&self, cx: &mut StepContext, inputs: &[Input]) -> Result<Vec<Record>> {
        let records: Vec<Record> = inputs
            .iter()
            .map(|input| {
                let content = match input {
                    Input::Prompt(text) => text.clone(),
                    Input::WorkResult(result) => serde_json::to_string(result).unwrap(),
                    Input::Exchange(exchange) => exchange_content(exchange),
                };
                record(
                    &self.ids,
                    None,
                    None,
                    input.source(),
                    content,
                    input.work_order_id(),
                )
            })
            .collect();
        cx.read = read(inputs);
        cx.produced = summary(&records);
        Ok(records)
    }
}

/// Each record gets its principal and channel. The agent's report is split into parts.
pub struct EnvelopeIngest {
    pub ids: Arc<Ids>,
    pub max_evidence_chars: usize,
}

impl Ingest for EnvelopeIngest {
    fn run(&self, cx: &mut StepContext, inputs: &[Input]) -> Result<Vec<Record>> {
        let mut records = vec![];
        for input in inputs {
            match input {
                Input::Prompt(text) => records.push(record(
                    &self.ids,
                    Some(OWNER),
                    Some(SUBMISSION),
                    "the owner's prompt",
                    text.clone(),
                    None,
                )),
                Input::Exchange(exchange) => records.push(record(
                    &self.ids,
                    Some(ENVIRONMENT),
                    Some(CAPTURE),
                    &exchange_label(exchange),
                    exchange_content(exchange),
                    exchange.work_order_id.clone(),
                )),
                Input::WorkResult(result) => records.extend(self.work_result(result)),
            }
        }
        cx.read = read(inputs);
        cx.produced = summary(&records);
        Ok(records)
    }
}

impl EnvelopeIngest {
    /// The agent's final message. Its report, when it gave one, is split into records.
    fn work_result(&self, result: &WorkResult) -> Vec<Record> {
        let order = Some(result.work_order_id.clone());
        let directory = PathBuf::from(&result.directory);
        let agent = |label: &str, content: String| {
            record(
                &self.ids,
                Some(AGENT),
                Some(REPORT),
                label,
                content,
                order.clone(),
            )
        };
        let Some(report) = last_json_object(&result.final_message) else {
            let label = format!("the agent's final message ({})", result.stop_reason);
            let message = if result.final_message.is_empty() {
                "(no message)".into()
            } else {
                result.final_message.clone()
            };
            return vec![agent(&label, message)];
        };
        let mut records = vec![];
        let assertions: Vec<String> = report
            .get("assertions")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(plain).collect())
            .unwrap_or_default();
        let summary = json!({
            "summary": report.get("summary"),
            "done": report.get("done"),
            "assertions": assertions,
            "stop_reason": result.stop_reason,
        });
        records.push(agent(
            "the agent's summary and assertions",
            summary.to_string(),
        ));
        for observation in report
            .get("observations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let what = observation
                .get("what")
                .map(plain)
                .unwrap_or_else(|| plain(observation));
            let source = observation.get("source").map(plain).unwrap_or_default();
            let mut content = format!("{what}\nsource: {source}");
            if let Some(evidence) = observation
                .get("evidence")
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty())
            {
                content.push('\n');
                content.push_str(&self.evidence(&directory, evidence));
            }
            let label = format!("observed: {}", what.chars().take(200).collect::<String>());
            records.push(agent(&label, content));
        }
        for capability in report
            .get("capabilities")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let mut capability = match capability {
                Value::Object(object) => object.clone(),
                other => Map::from_iter([("name".to_string(), Value::String(plain(other)))]),
            };
            if let Some(path) = capability
                .get("path")
                .and_then(Value::as_str)
                .map(str::to_string)
                && !Path::new(&path).is_absolute()
            {
                capability.insert(
                    "path".into(),
                    Value::String(directory.join(path).display().to_string()),
                );
            }
            let label = format!(
                "capability: {}",
                capability.get("name").map(plain).unwrap_or_default()
            );
            records.push(agent(&label, Value::Object(capability).to_string()));
        }
        records
    }

    /// The saved copy the agent named, read from its directory, or why it could not be.
    fn evidence(&self, directory: &Path, relative: &str) -> String {
        let base = match directory.canonicalize() {
            Ok(base) => base,
            Err(_) => return format!("evidence {relative}: the directory is gone"),
        };
        let Ok(path) = base.join(relative).canonicalize() else {
            return format!("evidence {relative}: no such file");
        };
        if !path.starts_with(&base) {
            return format!("evidence {relative}: outside the work order's directory, not read");
        }
        match fs::read(&path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let total = text.chars().count();
                let cut = if total <= self.max_evidence_chars {
                    String::new()
                } else {
                    format!(" (first {})", self.max_evidence_chars)
                };
                let kept: String = text.chars().take(self.max_evidence_chars).collect();
                format!("evidence {relative}{cut}:\n{kept}")
            }
            Err(_) => format!("evidence {relative}: no such file"),
        }
    }
}

fn plain(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
