//! The three Truth steps: evidence, judgment, and commit.
//!
//! The Truth is the current account: statements with a kind, a status, and their support. It
//! changes only by a revision: the judgment proposes a delta, and the commit checks it and writes
//! it as one Dolt commit. A statement is never deleted; a new version closes the old one.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::errors::{ReplyInvalid, Result, invalid};
use crate::model::ModelClient;
use crate::steps::{Ids, TruthCommit, TruthEvidence, TruthJudgment, statement_ids};
use crate::store::Store;
use crate::telemetry::StepContext;
use crate::values::{Component, OPERATIONS, STATEMENT_KINDS, STATUSES, Statement, now, short};

/// The statement kind a part becomes when no judgment is made.
pub fn kind_of_part(kind: &str) -> &'static str {
    match kind {
        "request" => "request",
        "constraint" => "constraint",
        "capability" => "capability",
        _ => "fact",
    }
}

pub fn render_part(component: &Component, width: Option<usize>) -> String {
    let text = width.map_or(component.text.clone(), |w| short(&component.text, w));
    let until = component
        .valid_until
        .as_ref()
        .map(|u| format!(" · valid until {u}"))
        .unwrap_or_default();
    format!(
        "[{} · {} · from {}{until}] {text}",
        component.component_id,
        component.kind,
        component.principal.as_deref().unwrap_or("unknown")
    )
}

fn component_ids(components: &[Component]) -> Vec<&String> {
    components.iter().map(|c| &c.component_id).collect()
}

// Evidence.

const EVIDENCE_PROMPT: &str = "Find which statements of the current account the new parts bear on.

Current statements:
{statements}

New parts:
{parts}

A part bears on a statement when it supports it, contradicts it, updates it, repeats it, or
makes it obsolete. Reply with one JSON object:
{\"links\": [{\"component_id\": \"...\", \"statement_ids\": [\"...\"]}]}
";

/// Every current statement is evidence. No model call.
pub struct NullEvidence;

impl TruthEvidence for NullEvidence {
    fn run(
        &self,
        cx: &mut StepContext,
        components: &[Component],
        truth: &[Statement],
    ) -> Result<Vec<Statement>> {
        cx.read = json!({"component_ids": component_ids(components), "statement_ids": statement_ids(truth)});
        cx.produced = json!({"statement_ids": statement_ids(truth)});
        Ok(truth.to_vec())
    }
}

/// One model call links each new part to the statements it bears on. Requests are always
/// evidence. With no statement or no part, no call is made.
pub struct ModelEvidence {
    pub client: Arc<ModelClient>,
    pub max_statement_chars: usize,
}

impl TruthEvidence for ModelEvidence {
    fn run(
        &self,
        cx: &mut StepContext,
        components: &[Component],
        truth: &[Statement],
    ) -> Result<Vec<Statement>> {
        cx.read = json!({"component_ids": component_ids(components), "statement_ids": statement_ids(truth)});
        let requests: Vec<Statement> = truth
            .iter()
            .filter(|s| s.kind == "request")
            .cloned()
            .collect();
        let others: Vec<&Statement> = truth.iter().filter(|s| s.kind != "request").collect();
        if others.is_empty() || components.is_empty() {
            cx.produced = json!({"statement_ids": statement_ids(&requests), "model_call": false});
            return Ok(requests);
        }
        let known: HashSet<&str> = others.iter().map(|s| s.statement_id.as_str()).collect();
        let parts: HashSet<&str> = components.iter().map(|c| c.component_id.as_str()).collect();
        let check = |reply: &Value| -> std::result::Result<HashSet<String>, ReplyInvalid> {
            let Some(links) = reply.get("links").and_then(Value::as_array) else {
                return invalid("the reply must be {\"links\": [...]}");
            };
            let mut linked = HashSet::new();
            for link in links {
                let part = link
                    .get("component_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !parts.contains(part) {
                    return invalid("each link names one new part by its component_id");
                }
                let Some(ids) = link.get("statement_ids").and_then(Value::as_array) else {
                    return invalid("statement_ids must be a list");
                };
                for id in ids {
                    let id = id.as_str().unwrap_or_default();
                    if !known.contains(id) {
                        return invalid("statement_ids must name current statements");
                    }
                    linked.insert(id.to_string());
                }
            }
            Ok(linked)
        };
        let prompt = EVIDENCE_PROMPT
            .replace(
                "{statements}",
                &others
                    .iter()
                    .map(|s| s.line(Some(self.max_statement_chars)))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .replace(
                "{parts}",
                &components
                    .iter()
                    .map(|c| render_part(c, None))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        let deadline = cx.deadline.clone();
        let linked =
            self.client
                .ask_checked(&prompt, check, &|| deadline.check(), &mut cx.calls)?;
        let mut evidence = requests;
        evidence.extend(
            others
                .into_iter()
                .filter(|s| linked.contains(&s.statement_id))
                .cloned(),
        );
        cx.produced = json!({"statement_ids": statement_ids(&evidence), "model_call": true});
        Ok(evidence)
    }
}

// Judgment.

const JUDGMENT_PROMPT: &str = "Keep the account of what is true for a system that works toward a request.
The time now is {now}.

Statements of the account that bear on the new parts:
{statements}

New parts:
{parts}

Propose the changes to the account. Operations:
- add a statement:
  {\"op\": \"add\", \"kind\": K, \"status\": S, \"text\": \"...\", \"support\": [component ids], \"valid_until\": null}
- supersede a statement with a newer account of the same thing:
  {\"op\": \"supersede\", \"statement_id\": \"...\", \"expected_version\": N, \"kind\": K, \"status\": S,
   \"text\": \"...\", \"support\": [component ids], \"valid_until\": null}
- dispute a statement that new parts contradict:
  {\"op\": \"dispute\", \"statement_id\": \"...\", \"expected_version\": N, \"support\": [component ids], \"note\": \"...\"}
- retire a statement that no longer holds:
  {\"op\": \"retire\", \"statement_id\": \"...\", \"expected_version\": N, \"support\": [component ids], \"note\": \"...\"}

Kinds K: fact, request, constraint, capability, goal_state (whether a request is met, and
which one), open_question (something the work must find out).
Status S: accepted (observed directly, or requested by the owner), asserted (stated but not
observed), disputed, unknown.
Keep exact values verbatim. Do not add a statement that repeats one in the account. Support
names only the new parts above. An empty list of operations is a valid reply.

Reply with one JSON object: {\"operations\": [...]}
";

/// Why an operation is not well formed, or None.
pub fn operation_problem(op: &Value) -> Option<String> {
    let name = op.get("op").and_then(Value::as_str).unwrap_or_default();
    if !OPERATIONS.contains(&name) {
        return Some(format!("op must be one of {}", OPERATIONS.join(", ")));
    }
    let support_ok = op
        .get("support")
        .and_then(Value::as_array)
        .is_some_and(|s| !s.is_empty() && s.iter().all(Value::is_string));
    if !support_ok {
        return Some("support must be a list of component ids, not empty".into());
    }
    if name != "add" {
        if !op.get("statement_id").is_some_and(Value::is_string) {
            return Some("statement_id must be a string".into());
        }
        if !op
            .get("expected_version")
            .is_some_and(|v| v.is_i64() || v.is_u64())
        {
            return Some("expected_version must be an integer".into());
        }
    }
    if name == "add" || name == "supersede" {
        let kind = op.get("kind").and_then(Value::as_str).unwrap_or_default();
        if !STATEMENT_KINDS.contains(&kind) {
            return Some(format!(
                "kind must be one of {}",
                STATEMENT_KINDS.join(", ")
            ));
        }
        let status = op.get("status").and_then(Value::as_str).unwrap_or_default();
        if !STATUSES.contains(&status) {
            return Some(format!("status must be one of {}", STATUSES.join(", ")));
        }
        if op
            .get("text")
            .and_then(Value::as_str)
            .is_none_or(|t| t.trim().is_empty())
        {
            return Some("text must not be empty".into());
        }
        if op
            .get("valid_until")
            .is_some_and(|u| !u.is_null() && !u.is_string())
        {
            return Some("valid_until must be a string or null".into());
        }
    }
    None
}

/// The operations of a reply, each with the fields of its kind of operation.
pub fn check_operations(reply: &Value) -> std::result::Result<Vec<Value>, ReplyInvalid> {
    let Some(operations) = reply.get("operations").and_then(Value::as_array) else {
        return invalid("the reply must be {\"operations\": [...]}");
    };
    for (n, op) in operations.iter().enumerate() {
        if let Some(problem) = operation_problem(op) {
            return invalid(format!("operation {n}: {problem}"));
        }
    }
    Ok(operations.clone())
}

/// Each new part becomes one accepted statement. No judgment, no model call.
pub struct NullJudgment;

impl TruthJudgment for NullJudgment {
    fn run(
        &self,
        cx: &mut StepContext,
        components: &[Component],
        evidence: &[Statement],
    ) -> Result<Vec<Value>> {
        let operations: Vec<Value> = components
            .iter()
            .map(|c| {
                json!({"op": "add", "kind": kind_of_part(&c.kind), "status": "accepted", "text": c.text,
                       "support": [c.component_id], "valid_until": c.valid_until})
            })
            .collect();
        cx.read = json!({"component_ids": component_ids(components), "statement_ids": statement_ids(evidence)});
        cx.produced = json!({"operations": operations.len()});
        Ok(operations)
    }
}

/// One model call proposes the delta. With no new part, no call is made.
pub struct ModelJudgment {
    pub client: Arc<ModelClient>,
    pub max_part_chars: usize,
}

impl TruthJudgment for ModelJudgment {
    fn run(
        &self,
        cx: &mut StepContext,
        components: &[Component],
        evidence: &[Statement],
    ) -> Result<Vec<Value>> {
        cx.read = json!({"component_ids": component_ids(components), "statement_ids": statement_ids(evidence)});
        if components.is_empty() {
            cx.produced = json!({"operations": 0, "model_call": false});
            return Ok(vec![]);
        }
        let statements = evidence
            .iter()
            .map(|s| s.line(None))
            .collect::<Vec<_>>()
            .join("\n");
        let prompt = JUDGMENT_PROMPT
            .replace("{now}", &now())
            .replace(
                "{statements}",
                if statements.is_empty() {
                    "(none yet)"
                } else {
                    &statements
                },
            )
            .replace(
                "{parts}",
                &components
                    .iter()
                    .map(|c| render_part(c, Some(self.max_part_chars)))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        let deadline = cx.deadline.clone();
        let operations = self.client.ask_checked(
            &prompt,
            check_operations,
            &|| deadline.check(),
            &mut cx.calls,
        )?;
        let mut by_op: BTreeMap<String, usize> = BTreeMap::new();
        for op in &operations {
            *by_op
                .entry(op["op"].as_str().unwrap_or_default().to_string())
                .or_default() += 1;
        }
        cx.produced = json!({"operations": operations.len(), "by_op": by_op, "model_call": true});
        Ok(operations)
    }
}

// Commit.

/// Checks the delta against the Truth and writes it as one revision.
///
/// `validated` holds three rules: support names known parts; a target is current at the expected
/// version; and a statement is `accepted` only with support from an observation, the
/// environment, or the owner, else it is written as `asserted`. `null_form` applies every
/// operation whose target exists, with no rule.
pub struct Commit {
    pub ids: Arc<Ids>,
    pub store: Arc<Store>,
    pub validated: bool,
}

impl Commit {
    fn problem(
        &self,
        op: &Value,
        current: &BTreeMap<String, Statement>,
        known: &HashMap<String, Component>,
    ) -> Option<String> {
        if op["op"] != "add" {
            let id = op["statement_id"].as_str().unwrap_or_default();
            let Some(target) = current.get(id) else {
                return Some(format!("{id} is not a current statement"));
            };
            let expected = op["expected_version"].as_i64().unwrap_or(-1);
            if self.validated && target.version != expected {
                return Some(format!(
                    "{id} is at version {}, not {expected}",
                    target.version
                ));
            }
        }
        if self.validated {
            let unknown: Vec<&str> = op["support"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|id| !known.contains_key(*id))
                .collect();
            if !unknown.is_empty() {
                return Some(format!(
                    "support names unknown parts: {}",
                    unknown.join(", ")
                ));
            }
        }
        None
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn optional_text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

impl TruthCommit for Commit {
    fn run(
        &self,
        cx: &mut StepContext,
        operations: &[Value],
        components: &[Component],
    ) -> Result<Vec<Statement>> {
        let mut current: BTreeMap<String, Statement> = self
            .store
            .current_statements()?
            .into_iter()
            .map(|s| (s.statement_id.clone(), s))
            .collect();
        let mut known: HashMap<String, Component> = components
            .iter()
            .map(|c| (c.component_id.clone(), c.clone()))
            .collect();
        let cited: Vec<String> = operations
            .iter()
            .flat_map(|op| strings(&op["support"]))
            .filter(|id| !known.contains_key(id))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        for component in self.store.components(&cited)? {
            known.insert(component.component_id.clone(), component);
        }
        let revision = self.store.revision_count()? + 1;
        let (mut new_versions, mut closed, mut rejected) = (vec![], vec![], vec![]);
        let mut downgraded = 0;
        for op in operations {
            if let Some(problem) =
                operation_problem(op).or_else(|| self.problem(op, &current, &known))
            {
                rejected.push((op.clone(), problem));
                continue;
            }
            let support: Vec<&Component> = strings(&op["support"])
                .iter()
                .filter_map(|id| known.get(id))
                .collect();
            let observed = support.iter().any(|c| c.observed());
            let mut status = op["status"].as_str().unwrap_or_default().to_string();
            if self.validated && status == "accepted" && !support.iter().any(|c| c.authoritative())
            {
                status = "asserted".into();
                downgraded += 1;
            }
            let statement = match op["op"].as_str().unwrap_or_default() {
                "add" => Statement {
                    statement_id: self.ids.next('S'),
                    version: 1,
                    kind: op["kind"].as_str().unwrap_or_default().into(),
                    status,
                    text: op["text"].as_str().unwrap_or_default().into(),
                    support: strings(&op["support"]),
                    observed,
                    revision,
                    valid_until: optional_text(&op["valid_until"]),
                    note: None,
                },
                name => {
                    let old = current[op["statement_id"].as_str().unwrap_or_default()].clone();
                    closed.push((old.statement_id.clone(), old.version));
                    if name == "supersede" {
                        Statement {
                            version: old.version + 1,
                            kind: op["kind"].as_str().unwrap_or_default().into(),
                            status,
                            text: op["text"].as_str().unwrap_or_default().into(),
                            support: strings(&op["support"]),
                            observed,
                            revision,
                            valid_until: optional_text(&op["valid_until"]),
                            note: None,
                            statement_id: old.statement_id,
                        }
                    } else {
                        let mut support = old.support.clone();
                        support.extend(strings(&op["support"]));
                        Statement {
                            version: old.version + 1,
                            status: if name == "dispute" {
                                "disputed".into()
                            } else {
                                "retired".into()
                            },
                            support,
                            observed: old.observed || observed,
                            revision,
                            note: optional_text(&op["note"]),
                            ..old
                        }
                    }
                }
            };
            if statement.status == "retired" {
                current.remove(&statement.statement_id);
            } else {
                current.insert(statement.statement_id.clone(), statement.clone());
            }
            new_versions.push(statement);
        }
        let commit = self.store.write_revision(
            revision,
            &cx.prompt_key,
            cx.pass,
            &new_versions,
            &closed,
            &rejected,
            downgraded,
        )?;
        cx.read = json!({"operations": operations.len(), "component_ids": known.keys().collect::<std::collections::BTreeSet<_>>()});
        cx.produced = json!({
            "revision": revision,
            "commit": commit,
            "applied": new_versions.iter().map(|s| format!("{} v{}", s.statement_id, s.version)).collect::<Vec<_>>(),
            "rejected": rejected.iter().map(|(op, reason)| json!({"operation": op, "reason": reason})).collect::<Vec<_>>(),
            "downgraded": downgraded,
        });
        Ok(current.into_values().collect())
    }
}
