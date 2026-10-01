//! Model calls through a logged-in agent tool, and the token counts each call reports.
//!
//! A learned step makes one call with no tools, through the adapter of the configured agent
//! tool. The tool's own login is the only credential. The counts come from what the tool
//! reports; none is estimated. They come from the tool's session file, so a call the time limit
//! ended reports what it spent.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use serde::Serialize;
use serde_json::Value;

use crate::errors::{LoopEnd, ReplyInvalid, Result};
use crate::tools::{self, AgentTool, Mode, Settings};

pub const SYSTEM_PROMPT: &str = "You are one step of a system that works toward a goal. Answer \
with exactly one JSON object and nothing else. Use no tool.";

/// Token counts as the tool reports them. `input_tokens` counts every input token, cached or
/// not; `cached_input_tokens` and `cache_write_tokens` are parts of it.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
}

impl Usage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.cached_input_tokens += other.cached_input_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
        self.output_tokens += other.output_tokens;
        self.reasoning_tokens += other.reasoning_tokens;
    }

    pub fn to_json(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap();
        value["total_tokens"] = self.total_tokens().into();
        value
    }
}

/// One call: the exact prompt, the exact reply, the reasoning the tool gave, the counts, and how
/// long it took.
#[derive(Debug, Clone, Default)]
pub struct ModelCall {
    pub prompt: String,
    pub reply: String,
    /// The text of each `reasoning` action of the call's own stream, in order; empty when the
    /// tool gave none.
    pub reasoning: Vec<String>,
    pub usage: Usage,
    pub duration_ms: f64,
    pub error: Option<String>,
}

impl ModelCall {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "prompt": self.prompt,
            "reply": self.reply,
            "reasoning": self.reasoning,
            "usage": self.usage.to_json(),
            "duration_ms": self.duration_ms,
            "error": self.error,
        })
    }
}

/// The JSON object in a reply. A code fence is removed; text around the object is skipped.
pub fn parse_json_reply(text: &str) -> std::result::Result<Value, ReplyInvalid> {
    let mut text = text.trim().to_string();
    if text.starts_with("```") {
        text = text
            .split_once('\n')
            .map(|(_, rest)| rest.to_string())
            .unwrap_or_default();
        if let Some(end) = text.rfind("```") {
            text.truncate(end);
        }
    }
    if let Ok(value) = serde_json::from_str(text.trim()) {
        return Ok(value);
    }
    let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) else {
        return Err(ReplyInvalid("the reply holds no JSON object".into()));
    };
    if end <= start {
        return Err(ReplyInvalid("the reply holds no JSON object".into()));
    }
    serde_json::from_str(&text[start..=end])
        .map_err(|e| ReplyInvalid(format!("the reply is not valid JSON: {e}")))
}

/// The last JSON object at the end of a message, or None. Used for the agent's report.
pub fn last_json_object(text: &str) -> Option<serde_json::Map<String, Value>> {
    let mut text = text.trim();
    if let Some(stripped) = text.strip_suffix("```") {
        text = stripped.trim_end();
    }
    let mut end = text.len();
    while let Some(index) = text[..end].rfind('{') {
        if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&text[index..]) {
            return Some(object);
        }
        end = index;
    }
    None
}

/// Calls the model of the configuration through the agent tool, with no tools enabled.
pub struct ModelClient {
    /// The adapter of the configured agent tool; None when `agent_harness` is `none`.
    pub tool: Option<Arc<dyn AgentTool>>,
    pub settings: Settings,
    pub scratch_root: PathBuf,
}

impl ModelClient {
    /// One call. A tool error or a time limit ends the loop; the call is kept for the record.
    pub fn ask(
        &self,
        prompt: &str,
        time_left: f64,
    ) -> std::result::Result<ModelCall, Box<(ModelCall, LoopEnd)>> {
        let mut call = ModelCall {
            prompt: prompt.to_string(),
            ..ModelCall::default()
        };
        let Some(tool) = &self.tool else {
            let error = "no agent tool is configured to reach a model".to_string();
            call.error = Some(error.clone());
            return Err(Box::new((call, LoopEnd::failed("model_error", error))));
        };
        let started = Instant::now();
        let workdir = match tempfile::Builder::new()
            .prefix("call-")
            .tempdir_in(&self.scratch_root)
        {
            Ok(dir) => dir,
            Err(e) => {
                return Err(Box::new((
                    call,
                    LoopEnd::failed("model_error", e.to_string()),
                )));
            }
        };
        let session = tools::run(
            tool.as_ref(),
            Mode::Call,
            &self.settings,
            prompt,
            workdir.path(),
            &workdir.path().with_extension("last.txt"),
            &[],
            time_left,
            &mut |_| {},
            &mut |_| {},
            &mut |_| {},
        );
        call.duration_ms = (started.elapsed().as_secs_f64() * 1000.0 * 1000.0).round() / 1000.0;
        call.usage = session.usage;
        call.reply = session.final_message;
        call.reasoning = session.reasoning;
        if session.stop_reason == "time_limit" {
            call.error = Some("time limit".into());
            let end =
                LoopEnd::truncated("time_limit", "a model call passed the time that was left");
            return Err(Box::new((call, end)));
        }
        if session.stop_reason == "tool_error" || session.error.is_some() {
            let error = session
                .error
                .unwrap_or_else(|| format!("exit {:?}: {}", session.exit_code, session.stderr));
            call.error = Some(error.clone());
            return Err(Box::new((call, LoopEnd::failed("model_error", error))));
        }
        Ok(call)
    }

    /// Ask, parse the JSON reply, and check it. One more try on a reply that fails the check.
    /// Every call is appended to `calls`, the failed ones too.
    pub fn ask_checked<T>(
        &self,
        prompt: &str,
        check: impl Fn(&Value) -> std::result::Result<T, ReplyInvalid>,
        time_left: &dyn Fn() -> Result<f64>,
        calls: &mut Vec<ModelCall>,
    ) -> Result<T> {
        let mut prompt = prompt.to_string();
        let mut message = String::new();
        for _attempt in 0..2 {
            let mut call = match self.ask(&prompt, time_left()?) {
                Ok(call) => call,
                Err(failed) => {
                    let (call, end) = *failed;
                    calls.push(call);
                    return Err(end);
                }
            };
            let checked = parse_json_reply(&call.reply).and_then(|reply| check(&reply));
            match checked {
                Ok(value) => {
                    calls.push(call);
                    return Ok(value);
                }
                Err(ReplyInvalid(why)) => {
                    message = why;
                    call.error = Some(message.clone());
                    prompt.push_str(&format!(
                        "\n\nYour last reply did not pass the check: {message}\nIt was:\n{}\nReply again.\n",
                        call.reply
                    ));
                    calls.push(call);
                }
            }
        }
        Err(LoopEnd::failed("model_reply_invalid", message))
    }
}
