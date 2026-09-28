//! The interpret step: records become typed parts.
//!
//! `null_form` makes one part of kind `unknown` from each record, with the record's text. `model`
//! asks the model to split the records into atomic parts of a known kind, and checks the reply:
//! each part names a record of this batch and a known kind. The principal of each part is copied
//! from its record by code. A record that does not fit the budget is listed, not interpreted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::errors::{ReplyInvalid, Result, invalid};
use crate::model::ModelClient;
use crate::steps::{Ids, Interpret};
use crate::telemetry::StepContext;
use crate::values::{COMPONENT_KINDS, Component, Record, short};

const PROMPT: &str = "Interpret new information for a system that keeps an account of what is known.

Split each record into atomic parts. For each part give:
- record_id: the record it comes from.
- kind: one of
  observation (something seen or measured directly),
  assertion (something stated as true without direct evidence, such as a conclusion),
  request (something someone asks for),
  constraint (a rule or limit on what may be done, or a condition of success),
  capability (a tool, script, or procedure that exists and can be used again),
  artifact (a value, file, or location that later work may need).
- text: the part in one sentence. Keep every exact value verbatim: numbers, codes, names,
  paths, addresses, and quoted text.
- valid_until: an ISO-8601 UTC time when the part stops being true, or null.

Leave out what carries no information. The source of each record is fixed; do not change it.

Records:
{records}

Reply with one JSON object: {\"components\": [{\"record_id\": \"...\", \"kind\": \"...\", \"text\": \"...\", \"valid_until\": null}]}
";

pub fn render_record(record: &Record, limit: usize) -> String {
    format!(
        "[{} · {} · {} · {}]\n{}",
        record.record_id,
        record.principal.as_deref().unwrap_or("unknown"),
        record.channel.as_deref().unwrap_or("unknown"),
        record.label,
        short(&record.content, limit)
    )
}

/// Each record becomes one part of kind `unknown`, with the record's text.
pub struct NullInterpret {
    pub ids: Arc<Ids>,
}

impl Interpret for NullInterpret {
    fn run(&self, cx: &mut StepContext, records: &[Record]) -> Result<Vec<Component>> {
        let components: Vec<Component> = records
            .iter()
            .map(|r| Component {
                component_id: self.ids.next('C'),
                record_id: r.record_id.clone(),
                kind: "unknown".into(),
                text: r.content.clone(),
                principal: r.principal.clone(),
                valid_until: None,
            })
            .collect();
        cx.read = json!({"record_ids": records.iter().map(|r| &r.record_id).collect::<Vec<_>>()});
        cx.produced = json!({"component_ids": components.iter().map(|c| &c.component_id).collect::<Vec<_>>()});
        Ok(components)
    }
}

/// One model call splits the batch into typed parts.
pub struct ModelInterpret {
    pub ids: Arc<Ids>,
    pub client: Arc<ModelClient>,
    pub max_record_chars: usize,
    pub max_batch_chars: usize,
}

/// A part of a reply, checked.
pub struct Part {
    pub record_id: String,
    pub kind: String,
    pub text: String,
    pub valid_until: Option<String>,
}

/// The parts of a reply, each naming a record of the batch and a known kind.
pub fn check_components(
    reply: &Value,
    record_ids: &HashSet<String>,
) -> std::result::Result<Vec<Part>, ReplyInvalid> {
    let Some(parts) = reply.get("components").and_then(Value::as_array) else {
        return invalid("the reply must be {\"components\": [...]}");
    };
    let mut checked = vec![];
    for (n, part) in parts.iter().enumerate() {
        let record_id = part
            .get("record_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !record_ids.contains(record_id) {
            return invalid(format!("component {n} names no record of this batch"));
        }
        let kind = part.get("kind").and_then(Value::as_str).unwrap_or_default();
        if !COMPONENT_KINDS.contains(&kind) || kind == "unknown" {
            return invalid(format!("component {n} has an unknown kind {kind:?}"));
        }
        let text = part.get("text").and_then(Value::as_str).unwrap_or_default();
        if text.trim().is_empty() {
            return invalid(format!("component {n} has no text"));
        }
        let valid_until = match part.get("valid_until") {
            None | Some(Value::Null) => None,
            Some(Value::String(until)) => Some(until.clone()),
            Some(_) => {
                return invalid(format!(
                    "component {n}: valid_until must be a string or null"
                ));
            }
        };
        checked.push(Part {
            record_id: record_id.into(),
            kind: kind.into(),
            text: text.into(),
            valid_until,
        });
    }
    Ok(checked)
}

impl Interpret for ModelInterpret {
    fn run(&self, cx: &mut StepContext, records: &[Record]) -> Result<Vec<Component>> {
        let mut shown: Vec<&Record> = vec![];
        let mut blocks = vec![];
        let mut used = 0;
        for record in records {
            let block = render_record(record, self.max_record_chars);
            let size = block.chars().count();
            if !shown.is_empty() && used + size > self.max_batch_chars {
                continue;
            }
            used += size;
            shown.push(record);
            blocks.push(block);
        }
        let shown_ids: HashSet<String> = shown.iter().map(|r| r.record_id.clone()).collect();
        let left_out: Vec<&String> = records
            .iter()
            .map(|r| &r.record_id)
            .filter(|id| !shown_ids.contains(*id))
            .collect();
        cx.read = json!({"record_ids": shown.iter().map(|r| &r.record_id).collect::<Vec<_>>(),
                         "chars": used, "not_interpreted": left_out});
        if shown.is_empty() {
            cx.produced = json!({"component_ids": []});
            return Ok(vec![]);
        }
        let principals: HashMap<&str, Option<String>> = shown
            .iter()
            .map(|r| (r.record_id.as_str(), r.principal.clone()))
            .collect();
        let prompt = PROMPT.replace("{records}", &blocks.join("\n\n"));
        let deadline = cx.deadline.clone();
        let parts = self.client.ask_checked(
            &prompt,
            |reply| check_components(reply, &shown_ids),
            &|| deadline.check(),
            &mut cx.calls,
        )?;
        let components: Vec<Component> = parts
            .into_iter()
            .map(|part| Component {
                component_id: self.ids.next('C'),
                principal: principals[part.record_id.as_str()].clone(),
                record_id: part.record_id,
                kind: part.kind,
                text: part.text,
                valid_until: part.valid_until,
            })
            .collect();
        let mut by_kind: BTreeMap<&str, usize> = BTreeMap::new();
        for c in &components {
            *by_kind.entry(&c.kind).or_default() += 1;
        }
        cx.produced = json!({"component_ids": components.iter().map(|c| &c.component_id).collect::<Vec<_>>(),
                             "by_kind": by_kind});
        Ok(components)
    }
}
