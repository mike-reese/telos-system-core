//! The Truth commit: its rules, on a real Dolt store.

use std::sync::Arc;

use serde_json::{Value, json};
use telos_system_core::composition::Deadline;
use telos_system_core::steps::truth::{Commit, check_operations};
use telos_system_core::steps::{Ids, TruthCommit};
use telos_system_core::store::{Station, Store};
use telos_system_core::telemetry::{Recorder, StepContext};
use telos_system_core::values::{AGENT, Component, ENVIRONMENT, OWNER, Statement};

fn store() -> (tempfile::TempDir, Arc<Store>) {
    let root = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::to(Box::new(std::io::sink())));
    let store = Arc::new(Store::open(&root.path().join("store"), recorder).unwrap());
    (root, store)
}

fn context(pass: i64) -> StepContext {
    StepContext::new(
        "truth_commit",
        "key",
        pass,
        None,
        Arc::new(Deadline::new(60.0)),
    )
}

/// The test's own reads of the store.
fn here() -> Station {
    Station::new("loop", "key", 1, None)
}

fn part(id: &str, kind: &str, principal: &str) -> Component {
    Component {
        component_id: id.into(),
        record_id: format!("R-{id}"),
        kind: kind.into(),
        text: format!("the text of {id}"),
        principal: Some(principal.into()),
        valid_until: None,
    }
}

fn add(text: &str, support: &[&str]) -> Value {
    json!({"op": "add", "kind": "fact", "status": "accepted", "text": text, "support": support})
}

fn commit(store: &Arc<Store>, validated: bool) -> Commit {
    Commit {
        ids: Arc::new(Ids::default()),
        store: store.clone(),
        validated,
    }
}

fn statuses(truth: &[Statement]) -> Vec<&str> {
    truth.iter().map(|s| s.status.as_str()).collect()
}

#[test]
fn an_assertion_alone_is_written_as_asserted_not_accepted() {
    let (_root, store) = store();
    let mut cx = context(1);
    let says = part("C-0001", "assertion", AGENT);
    let truth = commit(&store, true)
        .run(&mut cx, &[add("done", &["C-0001"])], &[says])
        .unwrap();
    assert_eq!(statuses(&truth), ["asserted"]);
    assert_eq!(cx.produced["downgraded"], 1);
}

#[test]
fn an_observation_the_environment_or_the_owner_supports_accepted() {
    for supporting in [
        part("C-1", "observation", AGENT),
        part("C-1", "unknown", ENVIRONMENT),
        part("C-1", "request", OWNER),
    ] {
        let (_root, store) = store();
        let truth = commit(&store, true)
            .run(&mut context(1), &[add("x", &["C-1"])], &[supporting])
            .unwrap();
        assert_eq!(statuses(&truth), ["accepted"]);
    }
}

#[test]
fn without_the_rule_an_assertion_is_accepted() {
    let (_root, store) = store();
    let says = part("C-0001", "assertion", AGENT);
    let truth = commit(&store, false)
        .run(&mut context(1), &[add("d", &["C-0001"])], &[says])
        .unwrap();
    assert_eq!(statuses(&truth), ["accepted"]);
}

#[test]
fn a_stale_expected_version_is_rejected_and_kept() {
    let (_root, store) = store();
    let saw = part("C-0002", "observation", AGENT);
    let commit = commit(&store, true);
    commit
        .run(
            &mut context(1),
            &[add("old", &["C-0002"])],
            std::slice::from_ref(&saw),
        )
        .unwrap();
    let stale = json!({"op": "supersede", "statement_id": "S-0001", "expected_version": 2, "kind": "fact",
                       "status": "accepted", "text": "new", "support": ["C-0002"]});
    let mut cx = context(2);
    let truth = commit.run(&mut cx, &[stale], &[saw]).unwrap();
    assert_eq!(
        truth.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
        ["old"]
    );
    assert_eq!(cx.produced["rejected"].as_array().unwrap().len(), 1);
    let rows = store
        .select(
            &here(),
            "rejections",
            "n",
            "SELECT n, reason FROM rejections",
            (),
        )
        .unwrap();
    let reason = rows[0]["reason"].as_str().unwrap();
    assert!(reason.contains("version 1"), "{reason}");
}

#[test]
fn supersede_keeps_the_old_version_as_history() {
    let (_root, store) = store();
    let commit = commit(&store, true);
    commit
        .run(
            &mut context(1),
            &[add("the code is 1234", &["C-0002"])],
            &[part("C-0002", "observation", AGENT)],
        )
        .unwrap();
    let newer = json!({"op": "supersede", "statement_id": "S-0001", "expected_version": 1, "kind": "fact",
                       "status": "accepted", "text": "the code is 5678", "support": ["C-0003"]});
    let truth = commit
        .run(
            &mut context(2),
            &[newer],
            &[part("C-0003", "unknown", ENVIRONMENT)],
        )
        .unwrap();
    assert_eq!(
        truth
            .iter()
            .map(|s| (s.version, s.text.as_str()))
            .collect::<Vec<_>>(),
        [(2, "the code is 5678")]
    );
    let rows = store
        .select(
            &here(),
            "statements",
            "statement_id",
            "SELECT statement_id, version, current FROM statements ORDER BY version",
            (),
        )
        .unwrap();
    let history: Vec<(i64, bool)> = rows
        .iter()
        .map(|r| {
            (
                r["version"].as_i64().unwrap(),
                r["current"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(history, [(1, false), (2, true)]);
}

#[test]
fn support_that_names_no_known_part_is_rejected() {
    let (_root, store) = store();
    let mut cx = context(1);
    let truth = commit(&store, true)
        .run(&mut cx, &[add("x", &["C-9999"])], &[])
        .unwrap();
    assert!(truth.is_empty());
    assert!(
        cx.produced["rejected"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("C-9999")
    );
}

#[test]
fn a_retired_statement_leaves_the_current_truth() {
    let (_root, store) = store();
    let commit = commit(&store, true);
    commit
        .run(
            &mut context(1),
            &[add("a limit of 3", &["C-0002"])],
            &[part("C-0002", "observation", AGENT)],
        )
        .unwrap();
    let retire = json!({"op": "retire", "statement_id": "S-0001", "expected_version": 1,
                        "support": ["C-0003"], "note": "the limit is gone"});
    let truth = commit
        .run(
            &mut context(2),
            &[retire],
            &[part("C-0003", "unknown", ENVIRONMENT)],
        )
        .unwrap();
    assert!(truth.is_empty());
    assert!(store.current_statements(&here()).unwrap().is_empty());
}

#[test]
fn the_reply_check_refuses_an_operation_with_no_support() {
    let reply = json!({"operations": [{"op": "add", "kind": "fact", "status": "accepted", "text": "x", "support": []}]});
    assert!(check_operations(&reply).is_err());
}
