//! The decide step and the confidence gate.
//!
//! `decide` reads the Truth and chooses a route: done, one work order, or blocked. Its
//! `null_form` gives the prompt itself to the agent as the first work order and decides done
//! after one work result: the plain agent. `model` makes one model call and checks the reply.
//!
//! `confidence_gate` checks the decision by rule. Its `null_form` passes it as is. `threshold`
//! refuses "done" without an accepted statement, and turns an irreversible work order below the
//! confidence threshold into an investigation that must not take the action. After a set number
//! of refusals of "done" in a row, the route becomes blocked.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::errors::{ReplyInvalid, Result, invalid};
use crate::model::ModelClient;
use crate::steps::{Decide, Gate, statement_ids};
use crate::telemetry::StepContext;
use crate::values::{ACTION_CLASSES, Decision, ROUTES, Statement, now};

/// One earlier work order of this prompt, as the next decision sees it.
#[derive(Debug, Clone)]
pub struct OrderSummary {
    pub work_order_id: String,
    pub goal: String,
    pub action_class: Option<String>,
    pub stop_reason: Option<String>,
}

/// What the loop knows about the prompt in progress.
#[derive(Debug, Clone, Default)]
pub struct PromptState {
    pub task: String,
    pub prompt_key: String,
    pub orders: Vec<OrderSummary>,
    /// Refusals of "done" by the gate in a row.
    pub refused_done: usize,
}

impl PromptState {
    pub fn new(task: &str, prompt_key: &str) -> Self {
        PromptState {
            task: task.into(),
            prompt_key: prompt_key.into(),
            ..Self::default()
        }
    }
}

/// The first work order is the prompt itself. After one work result, done. No model call.
pub struct NullDecide;

impl Decide for NullDecide {
    fn run(
        &self,
        cx: &mut StepContext,
        state: &PromptState,
        truth: &[Statement],
    ) -> Result<Decision> {
        cx.read = json!({"statement_ids": statement_ids(truth), "orders": state.orders.len()});
        let decision = if state.orders.is_empty() {
            Decision {
                goal: Some(state.task.clone()),
                ..Decision::route("work")
            }
        } else {
            Decision {
                note: Some("null form: one work order, then done".into()),
                ..Decision::route("done")
            }
        };
        cx.produced = serde_json::to_value(&decision).unwrap();
        Ok(decision)
    }
}

const DECIDE_PROMPT: &str = "Decide the next work toward the owner's request. You do not do the work.
An agent with a shell, a browser, files, and the network does it in its own directory. The agent
is given the address of the environment the request is about, and can act on it.
The time now is {now}. Time left for the whole request: {time_left} s.

The owner's request:
{task}

The current account (statement id, version, kind, status):
{statements}

Work orders so far:
{orders}

Choose one route:
- \"done\": the account shows, by accepted statements, that the request is met.
- \"work\": one work order for the agent.
- \"blocked\": the request cannot go on without something only the owner can give.

A work order has a goal, a done condition that can be checked, and an action class:
\"irreversible\" when the work may take an action that cannot be undone or that uses up a
limited attempt, else \"investigate\". Give your confidence that this route is right, 0 to 1.
The reason lists the statement ids the decision depends on.

Reply with one JSON object:
{\"route\": \"done|work|blocked\", \"reason\": [\"...\"], \"goal\": \"...\", \"done_condition\": \"...\",
\"action_class\": \"investigate|irreversible\", \"confidence\": 0.0, \"note\": \"...\"}
";

/// The prompt of the model form, for these inputs.
pub fn decide_prompt(task: &str, statements: &str, orders: &str, time_left: f64) -> String {
    DECIDE_PROMPT
        .replace("{now}", &now())
        .replace("{time_left}", &format!("{}", time_left.round() as i64))
        .replace("{task}", task)
        .replace(
            "{statements}",
            if statements.is_empty() {
                "(none yet)"
            } else {
                statements
            },
        )
        .replace(
            "{orders}",
            if orders.is_empty() {
                "(none yet)"
            } else {
                orders
            },
        )
}

/// A decision whose route is known, whose reason names current statements, and whose work
/// order, for the route "work", is complete.
pub fn check_decision(
    reply: &Value,
    statement_ids: &HashSet<String>,
) -> std::result::Result<Decision, ReplyInvalid> {
    let route = reply
        .get("route")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !ROUTES.contains(&route) {
        return invalid(format!("route must be one of {}", ROUTES.join(", ")));
    }
    let reason: Vec<String> = match reply.get("reason") {
        None | Some(Value::Null) => vec![],
        Some(Value::Array(items)) => items
            .iter()
            .map(|i| i.as_str().unwrap_or_default().to_string())
            .collect(),
        Some(_) => return invalid("reason must be a list"),
    };
    if !reason.iter().all(|id| statement_ids.contains(id)) {
        return invalid("reason must list current statement ids only");
    }
    let Some(confidence) = reply
        .get("confidence")
        .and_then(Value::as_f64)
        .filter(|c| (0.0..=1.0).contains(c))
    else {
        return invalid("confidence must be a number from 0 to 1");
    };
    let mut decision = Decision {
        reason: reason.clone(),
        confidence: Some(confidence),
        note: reply
            .get("note")
            .and_then(Value::as_str)
            .map(str::to_string),
        ..Decision::route(route)
    };
    if route == "work" {
        for name in ["goal", "done_condition"] {
            if reply
                .get(name)
                .and_then(Value::as_str)
                .is_none_or(|t| t.trim().is_empty())
            {
                return invalid(format!("a work order needs a {name}"));
            }
        }
        let class = reply
            .get("action_class")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !ACTION_CLASSES.contains(&class) {
            return invalid(format!(
                "action_class must be one of {}",
                ACTION_CLASSES.join(", ")
            ));
        }
        decision.goal = reply["goal"].as_str().map(str::to_string);
        decision.done_condition = reply["done_condition"].as_str().map(str::to_string);
        decision.action_class = Some(class.to_string());
    } else if reason.is_empty() {
        return invalid(format!("the route \"{route}\" needs a reason"));
    }
    Ok(decision)
}

/// One model call chooses the route and writes the work order.
pub struct ModelDecide {
    pub client: Arc<ModelClient>,
}

impl Decide for ModelDecide {
    fn run(
        &self,
        cx: &mut StepContext,
        state: &PromptState,
        truth: &[Statement],
    ) -> Result<Decision> {
        cx.read = json!({"statement_ids": statement_ids(truth), "orders": state.orders.len()});
        let orders = state
            .orders
            .iter()
            .map(|o| {
                format!(
                    "- {} ({}): {} → ended: {}",
                    o.work_order_id,
                    o.action_class.as_deref().unwrap_or("none"),
                    o.goal,
                    o.stop_reason.as_deref().unwrap_or("none")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let statements = truth
            .iter()
            .map(|s| s.line(None))
            .collect::<Vec<_>>()
            .join("\n");
        let prompt = decide_prompt(&state.task, &statements, &orders, cx.time_left()?);
        let ids: HashSet<String> = statement_ids(truth).into_iter().collect();
        let deadline = cx.deadline.clone();
        let decision = self.client.ask_checked(
            &prompt,
            |reply| check_decision(reply, &ids),
            &|| deadline.check(),
            &mut cx.calls,
        )?;
        cx.produced = serde_json::to_value(&decision).unwrap();
        Ok(decision)
    }
}

/// The decision passes as is.
pub struct NullGate;

impl Gate for NullGate {
    fn run(
        &self,
        cx: &mut StepContext,
        decision: Decision,
        _truth: &[Statement],
        _state: &mut PromptState,
        _threshold: f64,
    ) -> Result<Decision> {
        cx.read = json!({"route": decision.route});
        cx.produced = json!({"route": decision.route, "changed": false});
        Ok(decision)
    }
}

pub const HOLD_CONSTRAINT: &str = "Do not take any action that cannot be undone, and do not use up a \
limited attempt. Gather the evidence that would make the next step certain.";

/// Rules on the decision: evidence for "done", and the threshold for irreversible work.
pub struct ThresholdGate {
    pub max_refusals: usize,
}

impl ThresholdGate {
    fn check(
        &self,
        decision: Decision,
        truth: &[Statement],
        state: &PromptState,
        threshold: f64,
    ) -> (Decision, Option<&'static str>) {
        if decision.route == "done" {
            let accepted: HashSet<&str> = truth
                .iter()
                .filter(|s| s.status == "accepted")
                .map(|s| s.statement_id.as_str())
                .collect();
            if decision
                .reason
                .iter()
                .any(|id| accepted.contains(id.as_str()))
            {
                return (decision, None);
            }
            if state.refused_done + 1 > self.max_refusals {
                let note =
                    "done was refused too many times in a row: no accepted statement shows it";
                return (
                    Decision {
                        reason: decision.reason,
                        note: Some(note.into()),
                        ..Decision::route("blocked")
                    },
                    Some("done_unconfirmed"),
                );
            }
            let verify = Decision {
                reason: decision.reason,
                goal: Some(format!(
                    "Find out, by direct observation, whether this request is met, and report what you \
                     observe. Do not repeat work already done. The request: {}",
                    state.task
                )),
                done_condition: Some("An observation shows whether the request is met.".into()),
                action_class: Some("investigate".into()),
                confidence: decision.confidence,
                constraints: vec![HOLD_CONSTRAINT.into()],
                note: Some("done needs an accepted statement in its reason".into()),
                ..Decision::route("work")
            };
            return (verify, Some("done_unsupported"));
        }
        if decision.route == "work"
            && decision.action_class.as_deref() == Some("irreversible")
            && decision.confidence.is_none_or(|c| c < threshold)
        {
            let note = format!(
                "confidence {:?} is below the threshold {threshold}",
                decision.confidence
            );
            let mut constraints = decision.constraints.clone();
            constraints.push(HOLD_CONSTRAINT.into());
            let held = Decision {
                action_class: Some("investigate".into()),
                constraints,
                note: Some(note),
                ..decision
            };
            return (held, Some("below_threshold"));
        }
        (decision, None)
    }
}

impl Gate for ThresholdGate {
    fn run(
        &self,
        cx: &mut StepContext,
        decision: Decision,
        truth: &[Statement],
        state: &mut PromptState,
        threshold: f64,
    ) -> Result<Decision> {
        cx.read = json!({"route": decision.route, "reason": decision.reason,
                         "confidence": decision.confidence, "threshold": threshold});
        let (result, rule) = self.check(decision, truth, state, threshold);
        state.refused_done = if rule == Some("done_unsupported") {
            state.refused_done + 1
        } else {
            0
        };
        cx.produced = json!({"route": result.route, "changed": rule.is_some(), "rule": rule});
        Ok(result)
    }
}
