//! Ingest of the agent's report, and the brief the context steps make.

use std::sync::Arc;

use serde_json::json;
use telos_system_core::composition::Deadline;
use telos_system_core::steps::context::{StructuredAssemble, cut_to_budget};
use telos_system_core::steps::ingest::EnvelopeIngest;
use telos_system_core::steps::{Assemble, Ids, Ingest};
use telos_system_core::telemetry::StepContext;
use telos_system_core::values::{
    AGENT, Candidate, Input, OWNER, REPORT, Selection, WorkOrder, WorkResult,
};

fn context() -> StepContext {
    StepContext::new("key", 1, None, Arc::new(Deadline::new(60.0)))
}

fn ingest() -> EnvelopeIngest {
    EnvelopeIngest {
        ids: Arc::new(Ids::default()),
        max_evidence_chars: 1000,
    }
}

fn report_message(evidence: &str) -> String {
    let report = json!({
        "summary": "Read the page.",
        "observations": [{"what": "The page shows a word.", "source": "/", "evidence": evidence}],
        "assertions": ["The word is probably the answer."],
        "capabilities": [{"name": "fetch", "path": "fetch.sh", "use": "sh fetch.sh"}],
        "done": false,
    });
    format!("I read the page.\n{report}")
}

fn result(message: String, directory: &std::path::Path) -> Input {
    Input::WorkResult(WorkResult {
        work_order_id: "W-0001".into(),
        final_message: message,
        stop_reason: "ended".into(),
        directory: directory.display().to_string(),
    })
}

#[test]
fn the_envelope_splits_the_report_into_summary_observation_and_capability() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("evidence")).unwrap();
    std::fs::write(dir.path().join("evidence/page.html"), "<b>kestrel</b>").unwrap();
    let records = ingest()
        .run(
            &mut context(),
            &[result(report_message("evidence/page.html"), dir.path())],
        )
        .unwrap();
    let labels: Vec<&str> = records
        .iter()
        .map(|r| r.label.split(':').next().unwrap())
        .collect();
    assert_eq!(
        labels,
        [
            "the agent's summary and assertions",
            "observed",
            "capability"
        ]
    );
    assert!(
        records
            .iter()
            .all(|r| r.principal.as_deref() == Some(AGENT) && r.channel.as_deref() == Some(REPORT))
    );
    assert!(records[1].content.contains("<b>kestrel</b>"));
    let capability: serde_json::Value = serde_json::from_str(&records[2].content).unwrap();
    assert_eq!(
        capability["path"],
        dir.path().join("fetch.sh").display().to_string()
    );
}

#[test]
fn a_message_with_no_report_is_one_agent_record() {
    let dir = tempfile::tempdir().unwrap();
    let records = ingest()
        .run(
            &mut context(),
            &[result("I could not reach the page.".into(), dir.path())],
        )
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].content, "I could not reach the page.");
}

#[test]
fn evidence_outside_the_working_directory_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(dir.path().join("secret.txt"), "not for the record").unwrap();
    let records = ingest()
        .run(
            &mut context(),
            &[result(report_message("../secret.txt"), &workspace)],
        )
        .unwrap();
    assert!(!records[1].content.contains("not for the record"));
    assert!(records[1].content.contains("outside"));
}

#[test]
fn the_prompt_is_the_owners() {
    let records = ingest()
        .run(&mut context(), &[Input::Prompt("Post the word.".into())])
        .unwrap();
    assert_eq!(
        (records[0].principal.as_deref(), records[0].content.as_str()),
        (Some(OWNER), "Post the word.")
    );
}

fn candidate(id: &str, chars: usize) -> Candidate {
    Candidate {
        item_id: id.into(),
        kind: "statement".into(),
        text: "x".repeat(chars),
        label: id.into(),
    }
}

#[test]
fn the_budget_keeps_governing_items_first_and_lists_each_cut() {
    let items = [
        candidate("S-1", 400),
        candidate("S-2", 400),
        candidate("S-3", 400),
    ];
    let selection = cut_to_budget(&items, &["S-2".into()], &["S-1".into(), "S-3".into()], 200);
    let kept: Vec<&str> = selection
        .items()
        .iter()
        .map(|c| c.item_id.as_str())
        .collect();
    assert_eq!(kept, ["S-2", "S-1"]);
    assert_eq!(
        selection.excluded,
        [(
            "S-3".to_string(),
            "supporting, over the token budget".to_string()
        )]
    );
}

#[test]
fn an_unlabeled_candidate_is_listed_as_excluded() {
    let items = [candidate("S-1", 40), candidate("S-2", 40)];
    let selection = cut_to_budget(&items, &["S-1".into()], &[], 1000);
    assert_eq!(
        selection.excluded,
        [(
            "S-2".to_string(),
            "not labeled governing or supporting".to_string()
        )]
    );
}

#[test]
fn the_structured_brief_puts_records_in_files_and_asks_for_the_report() {
    let order = WorkOrder {
        work_order_id: "W-0002".into(),
        goal: "Post the word.".into(),
        done_condition: Some("The reply says correct.".into()),
        action_class: Some("investigate".into()),
        confidence: Some(0.8),
        reason: vec!["S-0001".into()],
        constraints: vec!["Do not guess.".into()],
        brief_dir: "/var/lib/system/briefs/W-0002".into(),
    };
    let statement = Candidate {
        item_id: "S-0001".into(),
        kind: "statement".into(),
        text: "[S-0001 v1 · fact · accepted] The word is x.".into(),
        label: "[S-0001]".into(),
    };
    let record = Candidate {
        item_id: "R-0004".into(),
        kind: "record".into(),
        text: "GET / → 200\n<b>kestrel</b>".into(),
        label: "[R-0004 · environment]".into(),
    };
    let selection = Selection {
        governing: vec![statement, record],
        ..Selection::default()
    };
    let brief = StructuredAssemble {
        max_inline_chars: 40,
    }
    .run(&mut context(), &order, &selection, "http://127.0.0.1:8001")
    .unwrap();
    assert_eq!(
        brief.files,
        [(
            "context/R-0004.txt".to_string(),
            "GET / → 200\n<b>kestrel</b>".to_string()
        )]
    );
    assert!(
        brief
            .text
            .contains("`/var/lib/system/briefs/W-0002/context/R-0004.txt`")
    );
    assert!(brief.text.contains("The word is x."));
    assert!(brief.text.contains("Do not guess."));
    assert!(brief.text.contains("\"observations\""));
    assert_eq!(brief.items, ["S-0001", "R-0004"]);
}
