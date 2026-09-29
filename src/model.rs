//! Model calls through a logged-in agent tool, and the token counts each call reports.
//!
//! A learned step makes one call with no tools: `codex exec` or `claude --print`. The tool's own
//! login is the only credential. The counts come from what the tool reports; none is estimated.
//! Codex keeps a session file per thread; its running token total is the count of a call the
//! time limit ended, which the event stream never reports.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::errors::{LoopEnd, ReplyInvalid, Result};
use crate::process::{self, run_streaming};

pub const CODEX: &str = "codex-cli";
pub const CLAUDE: &str = "claude-code";
pub const NO_AGENT: &str = "none";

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

fn count(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// The thread id a codex `thread.started` event names.
pub fn codex_thread_id(event: &Value) -> Option<String> {
    (event["type"] == "thread.started")
        .then(|| event["thread_id"].as_str().map(str::to_string))
        .flatten()
}

/// Where codex keeps its session files: `$CODEX_HOME/sessions`, or `~/.codex/sessions`.
fn codex_sessions_dir() -> PathBuf {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".codex")
        });
    home.join("sessions")
}

/// The session file of one codex thread under `dir`: `rollout-<time>-<thread id>.jsonl`, in a
/// directory by date.
pub fn find_rollout(dir: &Path, thread_id: &str) -> Option<PathBuf> {
    let suffix = format!("-{thread_id}.jsonl");
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(&suffix))
            {
                return Some(path);
            }
        }
    }
    None
}

/// The session file of one codex thread, where codex keeps it.
pub fn codex_rollout(thread_id: &str) -> Option<PathBuf> {
    find_rollout(&codex_sessions_dir(), thread_id)
}

/// The token counts of a codex session file: the running total of its last `token_count` event.
/// The file grows as the session runs, so a session the time limit ended has one too.
pub fn rollout_usage(text: &str) -> Option<Usage> {
    text.lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|row| row["type"] == "event_msg" && row["payload"]["type"] == "token_count")
        .find_map(|row| {
            let total = &row["payload"]["info"]["total_token_usage"];
            total.is_object().then(|| codex_usage(total))
        })
}

/// The counts of one codex `turn.completed` event.
pub fn codex_usage(usage: &Value) -> Usage {
    Usage {
        input_tokens: count(usage, "input_tokens"),
        cached_input_tokens: count(usage, "cached_input_tokens"),
        cache_write_tokens: count(usage, "cache_write_input_tokens"),
        output_tokens: count(usage, "output_tokens"),
        reasoning_tokens: count(usage, "reasoning_output_tokens"),
    }
}

/// The counts of one claude `result` event. Its `input_tokens` excludes the cache.
pub fn claude_usage(usage: &Value) -> Usage {
    let read = count(usage, "cache_read_input_tokens");
    let written = count(usage, "cache_creation_input_tokens");
    Usage {
        input_tokens: count(usage, "input_tokens") + read + written,
        cached_input_tokens: read,
        cache_write_tokens: written,
        output_tokens: count(usage, "output_tokens"),
        reasoning_tokens: usage
            .get("output_tokens_details")
            .map(|d| count(d, "thinking_tokens"))
            .unwrap_or(0),
    }
}

/// One call: the exact prompt, the exact reply, the counts, and how long it took.
#[derive(Debug, Clone, Default)]
pub struct ModelCall {
    pub prompt: String,
    pub reply: String,
    pub usage: Usage,
    pub duration_ms: f64,
    pub error: Option<String>,
}

impl ModelCall {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "prompt": self.prompt,
            "reply": self.reply,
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
    pub agent_harness: String,
    pub model_id: String,
    pub reasoning_effort: String,
    pub scratch_root: PathBuf,
    /// `container`: the container is the sandbox; the tool runs without one of its own.
    pub sandbox: String,
}

impl ModelClient {
    fn command(&self, workdir: &std::path::Path, last_message: &std::path::Path) -> Command {
        let mut command;
        if self.agent_harness == CODEX {
            command = process::command("codex");
            command.args(["exec", "--json", "--skip-git-repo-check"]);
            command.args(["--ignore-user-config", "-C"]).arg(workdir);
            if self.sandbox == "container" {
                command.arg("--dangerously-bypass-approvals-and-sandbox");
            } else {
                command.args(["-s", "read-only"]);
            }
            command.args(["-m", &self.model_id]);
            command.args([
                "-c",
                &format!("model_reasoning_effort={}", self.reasoning_effort),
            ]);
            command.arg("-o").arg(last_message).arg("-");
        } else {
            command = process::command("claude");
            command.args([
                "--print",
                "--output-format",
                "json",
                "--no-session-persistence",
            ]);
            command.args([
                "--model",
                &self.model_id,
                "--effort",
                &self.reasoning_effort,
            ]);
            command.args(["--tools", "", "--system-prompt", SYSTEM_PROMPT]);
        }
        command.current_dir(workdir);
        command
    }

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
        let last_message = workdir.path().with_extension("last.txt");
        let input = if self.agent_harness == CODEX {
            format!("{SYSTEM_PROMPT}\n\n{prompt}")
        } else {
            prompt.to_string()
        };
        let mut lines = Vec::new();
        let limit = Duration::from_secs_f64(time_left.max(0.0));
        let finished = run_streaming(
            self.command(workdir.path(), &last_message),
            &input,
            limit,
            |line| lines.push(line.to_string()),
        );
        call.duration_ms = (started.elapsed().as_secs_f64() * 1000.0 * 1000.0).round() / 1000.0;
        let finished = match finished {
            Ok(finished) => finished,
            Err(e) => {
                call.error = Some(e.to_string());
                return Err(Box::new((
                    call,
                    LoopEnd::failed("model_error", e.to_string()),
                )));
            }
        };
        if self.agent_harness == CODEX {
            let mut thread_id = None;
            for event in lines
                .iter()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            {
                if event["type"] == "turn.completed" {
                    call.usage.add(&codex_usage(&event["usage"]));
                }
                thread_id = thread_id.or_else(|| codex_thread_id(&event));
            }
            if let Some(id) = &thread_id
                && let Some(rollout) = codex_rollout(id)
                && let Ok(text) = fs::read_to_string(&rollout)
                && let Some(usage) = rollout_usage(&text)
            {
                call.usage = usage;
            }
            call.reply = fs::read_to_string(&last_message).unwrap_or_default();
            let _ = fs::remove_file(&last_message);
        }
        if finished.timed_out {
            call.error = Some("time limit".into());
            let end =
                LoopEnd::truncated("time_limit", "a model call passed the time that was left");
            return Err(Box::new((call, end)));
        }
        if self.agent_harness != CODEX
            && let Some(event) = lines
                .last()
                .and_then(|l| serde_json::from_str::<Value>(l).ok())
        {
            call.usage.add(&claude_usage(&event["usage"]));
            call.reply = event["result"].as_str().unwrap_or_default().to_string();
            if event["is_error"] == true {
                call.error = Some(if call.reply.is_empty() {
                    "the tool reported an error".into()
                } else {
                    call.reply.clone()
                });
            }
        }
        if finished.code != Some(0) || call.error.is_some() {
            let error = call
                .error
                .clone()
                .unwrap_or_else(|| format!("exit {:?}: {}", finished.code, finished.stderr));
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
