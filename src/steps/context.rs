//! The three context steps: retrieve, select, and assemble the brief the agent reads.
//!
//! Retrieve finds the items that might govern the work order: current statements, and records of
//! Knowledge. Select keeps the items that govern it, inside a token budget, and lists every item
//! it cuts. Assemble writes the brief. Its `null_form` gives only the goal and the environment's
//! address: with the other steps at `null_form` too, the agent reads the prompt and nothing else.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::errors::{ReplyInvalid, Result, invalid};
use crate::model::ModelClient;
use crate::steps::{Assemble, Retrieve, Select, statement_ids};
use crate::store::Store;
use crate::telemetry::StepContext;
use crate::values::{Brief, Candidate, Record, Selection, Statement, WorkOrder, short};

/// Statements of these kinds always go to retrieval's output.
const MANDATORY_KINDS: &[&str] = &["request", "constraint", "capability"];

pub fn statement_candidate(statement: &Statement) -> Candidate {
    Candidate {
        item_id: statement.statement_id.clone(),
        kind: "statement".into(),
        text: statement.line(None),
        label: statement.line(None),
    }
}

pub fn record_candidate(record: &Record) -> Candidate {
    Candidate {
        item_id: record.record_id.clone(),
        kind: "record".into(),
        text: record.content.clone(),
        label: format!(
            "[{} · {} · {}]",
            record.record_id,
            record.principal.as_deref().unwrap_or("unknown"),
            record.label
        ),
    }
}

pub fn render_order(order: &WorkOrder) -> String {
    let mut lines = vec![format!("Goal: {}", order.goal)];
    if let Some(done) = &order.done_condition {
        lines.push(format!("Done condition: {done}"));
    }
    lines.extend(order.constraints.iter().map(|c| format!("Constraint: {c}")));
    lines.join("\n")
}

fn item_ids(items: &[Candidate]) -> Vec<&String> {
    items.iter().map(|c| &c.item_id).collect()
}

/// A list of item ids from a reply, each one of the offered items.
fn id_list(
    reply: &Value,
    name: &str,
    offered: &HashMap<String, Candidate>,
) -> std::result::Result<Vec<String>, ReplyInvalid> {
    let items = match reply.get(name) {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(Value::Array(items)) => items,
        Some(_) => return invalid(format!("{name} must be a list")),
    };
    let ids: Vec<String> = items
        .iter()
        .map(|i| i.as_str().unwrap_or_default().to_string())
        .collect();
    let unknown: Vec<&String> = ids
        .iter()
        .filter(|id| !offered.contains_key(*id))
        .take(10)
        .collect();
    if !unknown.is_empty() {
        return invalid(format!("unknown item ids: {unknown:?}"));
    }
    Ok(ids)
}

// Retrieve.

/// Every current statement. No model call.
pub struct NullRetrieve;

impl Retrieve for NullRetrieve {
    fn run(
        &self,
        cx: &mut StepContext,
        _order: &WorkOrder,
        truth: &[Statement],
    ) -> Result<Vec<Candidate>> {
        let candidates: Vec<Candidate> = truth.iter().map(statement_candidate).collect();
        cx.read = json!({"statement_ids": statement_ids(truth), "record_ids": []});
        cx.produced = json!({"item_ids": item_ids(&candidates)});
        Ok(candidates)
    }
}

const RETRIEVE_PROMPT: &str = "Find what an agent might need for one work order.

The work order:
{order}

Items (current statements, then records of what was seen and said):
{items}

List every item the work might need. Prefer recall: an extra item costs little, a missing one
costs the work. Reply with one JSON object: {\"item_ids\": [\"...\"]}
";

/// One model call picks candidates from the statements and Knowledge. Requests, constraints,
/// and capabilities always come along.
pub struct ModelRetrieve {
    pub client: Arc<ModelClient>,
    pub store: Arc<Store>,
    pub max_label_chars: usize,
}

impl Retrieve for ModelRetrieve {
    fn run(
        &self,
        cx: &mut StepContext,
        order: &WorkOrder,
        truth: &[Statement],
    ) -> Result<Vec<Candidate>> {
        let records = self.store.records()?;
        let offered: Vec<Candidate> = truth
            .iter()
            .map(statement_candidate)
            .chain(records.iter().map(record_candidate))
            .collect();
        cx.read = json!({"statement_ids": statement_ids(truth),
                         "record_ids": records.iter().map(|r| &r.record_id).collect::<Vec<_>>()});
        let mandatory: Vec<String> = truth
            .iter()
            .filter(|s| MANDATORY_KINDS.contains(&s.kind.as_str()))
            .map(|s| s.statement_id.clone())
            .collect();
        if offered.is_empty() {
            cx.produced = json!({"item_ids": [], "model_call": false});
            return Ok(vec![]);
        }
        let by_id: HashMap<String, Candidate> = offered
            .iter()
            .map(|c| (c.item_id.clone(), c.clone()))
            .collect();
        let lines = offered
            .iter()
            .map(|c| short(&c.label, self.max_label_chars))
            .collect::<Vec<_>>()
            .join("\n");
        let prompt = RETRIEVE_PROMPT
            .replace("{order}", &render_order(order))
            .replace("{items}", &lines);
        let deadline = cx.deadline.clone();
        let picked = self.client.ask_checked(
            &prompt,
            |reply| match reply.get("item_ids") {
                Some(Value::Array(_)) => id_list(reply, "item_ids", &by_id),
                _ => invalid("the reply must be {\"item_ids\": [...]}"),
            },
            &|| deadline.check(),
            &mut cx.calls,
        )?;
        let mut seen = HashSet::new();
        let chosen: Vec<String> = mandatory
            .iter()
            .chain(picked.iter())
            .filter(|id| seen.insert((*id).clone()))
            .cloned()
            .collect();
        cx.produced = json!({"item_ids": chosen, "mandatory": mandatory, "model_call": true});
        Ok(chosen.iter().map(|id| by_id[id].clone()).collect())
    }
}

// Select.

/// Every candidate, no budget. No model call.
pub struct NullSelect;

impl Select for NullSelect {
    fn run(
        &self,
        cx: &mut StepContext,
        _order: &WorkOrder,
        candidates: Vec<Candidate>,
    ) -> Result<Selection> {
        cx.read = json!({"item_ids": item_ids(&candidates)});
        cx.produced = json!({"governing": item_ids(&candidates), "supporting": [], "excluded": [],
                             "tokens": candidates.iter().map(Candidate::tokens).sum::<usize>()});
        Ok(Selection {
            governing: candidates,
            ..Selection::default()
        })
    }
}

const SELECT_PROMPT: &str = "Choose the context an agent needs for one work order.

The work order:
{order}

Candidates:
{candidates}

Label each candidate: \"governing\" (the work depends on it), \"supporting\" (useful background),
or leave it out. Name anything the work will need that no candidate gives.
Reply with one JSON object:
{\"governing\": [\"...\"], \"supporting\": [\"...\"], \"missing\": [\"...\"]}
";

/// Governing items first, then supporting ones, while they fit the budget. Every item that does
/// not go into the brief is listed with its reason.
pub fn cut_to_budget(
    candidates: &[Candidate],
    governing: &[String],
    supporting: &[String],
    token_budget: usize,
) -> Selection {
    let by_id: HashMap<&str, &Candidate> =
        candidates.iter().map(|c| (c.item_id.as_str(), c)).collect();
    let mut selection = Selection::default();
    let mut used = 0;
    let mut placed: HashSet<String> = HashSet::new();
    let supporting_only: Vec<String> = supporting
        .iter()
        .filter(|id| !governing.contains(id))
        .cloned()
        .collect();
    for (label, ids) in [
        ("governing", governing.to_vec()),
        ("supporting", supporting_only),
    ] {
        for id in ids {
            if !placed.insert(id.clone()) {
                continue;
            }
            let Some(item) = by_id.get(id.as_str()) else {
                continue;
            };
            if used + item.tokens() > token_budget {
                selection
                    .excluded
                    .push((id, format!("{label}, over the token budget")));
                continue;
            }
            used += item.tokens();
            if label == "governing" {
                selection.governing.push((*item).clone());
            } else {
                selection.supporting.push((*item).clone());
            }
        }
    }
    for candidate in candidates {
        if !placed.contains(&candidate.item_id) {
            selection.excluded.push((
                candidate.item_id.clone(),
                "not labeled governing or supporting".into(),
            ));
        }
    }
    selection
}

/// One model call labels the candidates; code cuts them to the token budget, governing items
/// first. Every cut item is listed with its reason.
pub struct ModelSelect {
    pub client: Arc<ModelClient>,
    pub token_budget: usize,
    pub max_item_chars: usize,
}

impl Select for ModelSelect {
    fn run(
        &self,
        cx: &mut StepContext,
        order: &WorkOrder,
        candidates: Vec<Candidate>,
    ) -> Result<Selection> {
        cx.read = json!({"item_ids": item_ids(&candidates)});
        if candidates.is_empty() {
            cx.produced =
                json!({"governing": [], "supporting": [], "excluded": [], "model_call": false});
            return Ok(Selection::default());
        }
        let by_id: HashMap<String, Candidate> = candidates
            .iter()
            .map(|c| (c.item_id.clone(), c.clone()))
            .collect();
        let blocks = candidates
            .iter()
            .map(|c| format!("[{}] {}", c.item_id, short(&c.text, self.max_item_chars)))
            .collect::<Vec<_>>()
            .join("\n\n");
        let prompt = SELECT_PROMPT
            .replace("{order}", &render_order(order))
            .replace("{candidates}", &blocks);
        let deadline = cx.deadline.clone();
        let (governing, supporting, missing) = self.client.ask_checked(
            &prompt,
            |reply| {
                if !reply.is_object() {
                    return invalid("the reply must be a JSON object");
                }
                let missing = match reply.get("missing") {
                    None | Some(Value::Null) => vec![],
                    Some(Value::Array(items)) => items
                        .iter()
                        .map(|i| i.as_str().unwrap_or_default().to_string())
                        .collect(),
                    Some(_) => return invalid("missing must be a list"),
                };
                Ok((
                    id_list(reply, "governing", &by_id)?,
                    id_list(reply, "supporting", &by_id)?,
                    missing,
                ))
            },
            &|| deadline.check(),
            &mut cx.calls,
        )?;
        let mut selection = cut_to_budget(&candidates, &governing, &supporting, self.token_budget);
        selection.missing = missing;
        cx.produced = json!({
            "governing": item_ids(&selection.governing),
            "supporting": item_ids(&selection.supporting),
            "excluded": selection.excluded.iter().map(|(id, why)| json!({"item_id": id, "reason": why})).collect::<Vec<_>>(),
            "missing": selection.missing,
            "tokens": selection.items().iter().map(|c| c.tokens()).sum::<usize>(),
            "model_call": true,
        });
        Ok(selection)
    }
}

// Assemble.

/// The goal and the environment's address. Nothing else.
pub struct NullAssemble;

impl Assemble for NullAssemble {
    fn run(
        &self,
        cx: &mut StepContext,
        order: &WorkOrder,
        selection: &Selection,
        url: &str,
    ) -> Result<Brief> {
        let brief = Brief {
            text: format!("{}\n\nThe environment is at {url}.\n", order.goal),
            ..Brief::default()
        };
        cx.read =
            json!({"item_ids": selection.items().iter().map(|c| &c.item_id).collect::<Vec<_>>()});
        cx.produced = json!({"items": [], "tokens": brief.tokens(), "files": []});
        Ok(brief)
    }
}

pub const REPORT: &str = "## When you finish

Save a raw copy of anything you observe that later work may need (a page, a reply, a file)
under `evidence/` in your working directory. End your final message with one JSON object and nothing
after it:

{\"summary\": \"...\",
 \"observations\": [{\"what\": \"...\", \"source\": \"address or path\", \"evidence\": \"evidence/... or null\"}],
 \"assertions\": [\"...\"],
 \"capabilities\": [{\"name\": \"...\", \"path\": \"...\", \"use\": \"...\"}],
 \"done\": false}

\"observations\" holds only what you saw or measured directly. \"assertions\" holds your
conclusions and anything you did not observe. \"capabilities\" lists any script or tool you made
that later work can run again. \"done\" says whether you believe the done condition is met.
";

/// The brief: the work order, the Truth items inline, records as files, and the report.
pub struct StructuredAssemble {
    pub max_inline_chars: usize,
}

impl Assemble for StructuredAssemble {
    fn run(
        &self,
        cx: &mut StepContext,
        order: &WorkOrder,
        selection: &Selection,
        url: &str,
    ) -> Result<Brief> {
        let mut lines = vec![
            format!("# Work order {}", order.work_order_id),
            String::new(),
            format!(
                "The environment is at {url}. Your working directory is the workspace; it holds \
                 what earlier work left there."
            ),
            String::new(),
            render_order(order),
        ];
        let items = selection.items();
        let statements: Vec<&&Candidate> = items.iter().filter(|c| c.kind == "statement").collect();
        let records: Vec<&&Candidate> = items.iter().filter(|c| c.kind == "record").collect();
        let mut files = vec![];
        if !statements.is_empty() {
            lines.extend([String::new(), "## What is known".into(), String::new()]);
            lines.extend(statements.iter().map(|c| format!("- {}", c.text)));
        }
        if !records.is_empty() {
            lines.extend([String::new(), "## Records".into(), String::new()]);
            for c in records {
                let path = format!("context/{}.txt", c.item_id);
                let full = std::path::Path::new(&order.brief_dir).join(&path);
                let excerpt = short(&c.text.replace('\n', " "), self.max_inline_chars);
                lines.push(format!(
                    "- {} {excerpt} (full text: `{}`)",
                    c.label,
                    full.display()
                ));
                files.push((path, c.text.clone()));
            }
        }
        if !selection.missing.is_empty() {
            lines.extend([String::new(), "## Not known yet".into(), String::new()]);
            lines.extend(selection.missing.iter().map(|m| format!("- {m}")));
        }
        lines.extend([String::new(), REPORT.to_string()]);
        let brief = Brief {
            text: lines.join("\n"),
            items: items.iter().map(|c| c.item_id.clone()).collect(),
            files,
        };
        cx.read = json!({"item_ids": brief.items});
        cx.produced = json!({"items": brief.items, "tokens": brief.tokens(),
                             "files": brief.files.iter().map(|(p, _)| p).collect::<Vec<_>>()});
        Ok(brief)
    }
}
