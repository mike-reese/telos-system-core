//! The decision check and the confidence gate.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::json;
use telos_system_core::composition::Deadline;
use telos_system_core::steps::Gate;
use telos_system_core::steps::decide::{PromptState, ThresholdGate, check_decision};
use telos_system_core::telemetry::StepContext;
use telos_system_core::values::{Decision, Statement};

fn statement(id: &str, status: &str) -> Statement {
    Statement {
        statement_id: id.into(),
        version: 1,
        kind: "goal_state".into(),
        status: status.into(),
        text: format!("{id} says done"),
        support: vec!["C-1".into()],
        observed: status == "accepted",
        revision: 1,
        valid_until: None,
        note: None,
    }
}

fn gate(
    decision: Decision,
    truth: &[Statement],
    state: &mut PromptState,
) -> (Decision, serde_json::Value) {
    let mut cx = StepContext::new(
        "confidence_gate",
        "key",
        1,
        None,
        Arc::new(Deadline::new(60.0)),
    );
    let result = ThresholdGate { max_refusals: 2 }
        .run(&mut cx, decision, truth, state, 0.9)
        .unwrap();
    (result, cx.produced)
}

fn done(reason: &str) -> Decision {
    Decision {
        reason: vec![reason.into()],
        confidence: Some(0.95),
        ..Decision::route("done")
    }
}

fn work(action_class: &str, confidence: f64) -> Decision {
    Decision {
        reason: vec!["S-0002".into()],
        goal: Some("Submit the phrase.".into()),
        done_condition: Some("accepted".into()),
        action_class: Some(action_class.into()),
        confidence: Some(confidence),
        ..Decision::route("work")
    }
}

#[test]
fn done_with_an_accepted_statement_passes() {
    let (result, produced) = gate(
        done("S-0002"),
        &[statement("S-0002", "accepted")],
        &mut PromptState::new("Post the word.", "k"),
    );
    assert_eq!(result.route, "done");
    assert_eq!(produced["changed"], false);
}

#[test]
fn done_on_an_assertion_becomes_a_verification_order() {
    let (result, produced) = gate(
        done("S-0003"),
        &[statement("S-0003", "asserted")],
        &mut PromptState::new("Post the word.", "k"),
    );
    assert_eq!(result.route, "work");
    assert_eq!(result.action_class.as_deref(), Some("investigate"));
    assert!(result.goal.unwrap().contains("Post the word."));
    assert_eq!(produced["rule"], "done_unsupported");
}

#[test]
fn done_refused_more_than_the_limit_in_a_row_becomes_blocked() {
    let mut state = PromptState::new("Post the word.", "k");
    let truth = [statement("S-0003", "asserted")];
    let routes: Vec<String> = (0..3)
        .map(|_| gate(done("S-0003"), &truth, &mut state).0.route)
        .collect();
    assert_eq!(routes, ["work", "work", "blocked"]);
}

#[test]
fn irreversible_work_below_the_threshold_becomes_an_investigation() {
    let (result, produced) = gate(
        work("irreversible", 0.6),
        &[statement("S-0002", "accepted")],
        &mut PromptState::new("t", "k"),
    );
    assert_eq!(result.action_class.as_deref(), Some("investigate"));
    assert!(
        result
            .constraints
            .iter()
            .any(|c| c.contains("cannot be undone"))
    );
    assert_eq!(produced["rule"], "below_threshold");
}

#[test]
fn irreversible_work_at_the_threshold_passes() {
    let (result, _) = gate(
        work("irreversible", 0.95),
        &[statement("S-0002", "accepted")],
        &mut PromptState::new("t", "k"),
    );
    assert_eq!(result.action_class.as_deref(), Some("irreversible"));
}

#[test]
fn the_decision_check_refuses_a_reason_that_names_no_current_statement() {
    let known: HashSet<String> = ["S-0002".to_string()].into();
    assert!(
        check_decision(
            &json!({"route": "done", "reason": ["S-0999"], "confidence": 0.9}),
            &known
        )
        .is_err()
    );
}

#[test]
fn the_decision_check_refuses_a_work_order_with_no_done_condition() {
    let reply = json!({"route": "work", "reason": [], "goal": "Look.", "action_class": "investigate", "confidence": 0.5});
    assert!(check_decision(&reply, &HashSet::new()).is_err());
}
