//! The reasoning a tool gives: the claude adapter's `reasoning` actions, and the reasoning of a
//! call's own stream kept in order. The input is lines of a claude stream, as the tool writes
//! them; no model is called.

use serde_json::json;
use telos_system_core::tools::{ClaudeCode, Session, claude};

/// One assistant event of a claude stream, with the content blocks given.
fn assistant(content: serde_json::Value) -> serde_json::Value {
    json!({"type": "assistant", "session_id": "s-1", "message": {"id": "m-1", "content": content}})
}

#[test]
fn a_thinking_block_with_text_is_a_reasoning_action_and_one_with_no_text_is_none() {
    let with_text = assistant(json!([
        {"type": "thinking", "thinking": "The page swaps in a real token. Call that endpoint.",
         "signature": "abc"},
    ]));
    let without_text = assistant(json!([
        {"type": "thinking", "thinking": "", "signature": "def"},
    ]));
    let actions = claude::actions(&with_text);
    assert_eq!(actions.len(), 1);
    assert_eq!(
        (actions[0].tool.as_str(), actions[0].reference.as_str()),
        (
            "reasoning",
            "The page swaps in a real token. Call that endpoint."
        )
    );
    assert!(claude::actions(&without_text).is_empty());
}

#[test]
fn a_call_keeps_the_reasoning_of_its_own_stream_in_order() {
    let lines = [
        assistant(
            json!([{"type": "thinking", "thinking": "First, read the records.", "signature": "a"}]),
        ),
        assistant(json!([{"type": "thinking", "thinking": "", "signature": "b"}])),
        assistant(json!([{"type": "text", "text": "{\"components\": []}"}])),
        assistant(
            json!([{"type": "thinking", "thinking": "Then check the reply.", "signature": "c"}]),
        ),
    ];
    let mut session = Session::default();
    for line in &lines {
        session.read_line(&ClaudeCode, &line.to_string());
    }
    assert_eq!(
        session.reasoning,
        ["First, read the records.", "Then check the reply."]
    );
}
