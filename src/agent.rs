//! The inner loop: the agent tool does one work order in its own directory.
//!
//! The brief goes to the tool on stdin. Every line of the tool's event stream is handed on raw,
//! and each tool call is also handed on as one normalized action: the tool, and the command,
//! file, or address it used. The run ends when the tool exits or when the time is up. The tool's
//! own session file is kept beside the brief, and its token counts come from that file, so a
//! run the time limit ended still reports what it spent.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::model::{CODEX, NO_AGENT, Usage, claude_usage, codex_usage};
use crate::process::{self, run_streaming};

/// The command inside a `bash -lc '...'` wrapper, as codex runs a shell command.
pub fn unwrap_shell(command: &str) -> String {
    static WRAP: OnceLock<Regex> = OnceLock::new();
    let wrap = WRAP.get_or_init(|| {
        Regex::new(
            r#"(?s)^(?:/usr/bin/|/bin/)?(?:ba)?sh\s+-l?c\s+(?:'(?P<single>.*)'|"(?P<double>.*)")$"#,
        )
        .unwrap()
    });
    match wrap.captures(command.trim()) {
        Some(found) => match (found.name("single"), found.name("double")) {
            (Some(inner), _) => inner.as_str().replace("'\\''", "'"),
            (_, Some(inner)) => inner.as_str().to_string(),
            _ => command.to_string(),
        },
        None => command.to_string(),
    }
}

/// One thing the agent did: a tool call, a message, or a note of its reasoning.
#[derive(Debug, Clone, Serialize, PartialEq, schemars::JsonSchema)]
pub struct Action {
    /// `shell`, `file_change`, `message`, `reasoning`, `web_search`, or the tool's own name.
    pub tool: String,
    /// The command, the file path, the address, or the text.
    pub reference: String,
    pub status: Option<String>,
    pub exit_code: Option<i64>,
    /// The whole output of a command.
    pub output: Option<String>,
}

impl Action {
    fn new(tool: &str, reference: impl Into<String>) -> Self {
        let reference: String = reference.into();
        Action {
            tool: tool.to_string(),
            reference,
            status: None,
            exit_code: None,
            output: None,
        }
    }
}

/// How one work order ended in the inner loop.
#[derive(Debug, Clone, Default)]
pub struct AgentRun {
    pub final_message: String,
    pub usage: Usage,
    pub actions: usize,
    pub exit_code: Option<i32>,
    /// `ended`, `time_limit`, `tool_error`, or `no_agent`.
    pub stop_reason: String,
    pub stderr_tail: String,
    /// The copy of the tool's own session file beside the brief, when the tool kept one.
    pub session_file: Option<String>,
}

/// The name of the session file's copy in the work order's own directory.
pub const SESSION_FILE: &str = "session.jsonl";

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

fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The actions of one codex event line.
pub fn codex_actions(event: &Value) -> Vec<Action> {
    if event["type"] != "item.completed" {
        return vec![];
    }
    let item = &event["item"];
    let status = item["status"].as_str().map(str::to_string);
    match item["type"].as_str().unwrap_or_default() {
        "command_execution" => {
            let mut action = Action::new("shell", unwrap_shell(&text_of(&item["command"])));
            action.status = status;
            action.exit_code = item["exit_code"].as_i64();
            action.output = item["aggregated_output"].as_str().map(str::to_string);
            vec![action]
        }
        "file_change" => item["changes"]
            .as_array()
            .map(|changes| {
                changes
                    .iter()
                    .map(|c| {
                        let kind = c["kind"].as_str().unwrap_or("change");
                        let mut action =
                            Action::new("file_change", format!("{kind} {}", text_of(&c["path"])));
                        action.status = status.clone();
                        action
                    })
                    .collect()
            })
            .unwrap_or_default(),
        "agent_message" => vec![Action::new("message", text_of(&item["text"]))],
        "reasoning" => vec![Action::new("reasoning", text_of(&item["text"]))],
        "web_search" => vec![Action::new("web_search", text_of(&item["query"]))],
        "mcp_tool_call" => {
            let name = format!(
                "mcp:{}.{}",
                text_of(&item["server"]),
                text_of(&item["tool"])
            );
            let mut action = Action::new(&name, item["arguments"].to_string());
            action.status = status;
            vec![action]
        }
        other => vec![Action::new(other, item.to_string())],
    }
}

/// The input field that names what a claude tool call used.
const CLAUDE_REFERENCE: &[&str] = &[
    "command",
    "file_path",
    "url",
    "path",
    "pattern",
    "query",
    "notebook_path",
];

/// The actions of one claude stream event.
pub fn claude_actions(event: &Value) -> Vec<Action> {
    if event["type"] != "assistant" {
        return vec![];
    }
    let mut actions = vec![];
    for block in event["message"]["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("tool_use") => {
                let given = &block["input"];
                let reference = CLAUDE_REFERENCE
                    .iter()
                    .find_map(|key| given.get(*key).map(text_of))
                    .unwrap_or_else(|| given.to_string());
                actions.push(Action::new(&text_of(&block["name"]), reference));
            }
            Some("text") => actions.push(Action::new("message", text_of(&block["text"]))),
            _ => {}
        }
    }
    actions
}

/// The agent of the configuration: none, codex-cli, or claude-code.
pub struct Agent {
    pub name: String,
    model_id: String,
    reasoning_effort: String,
    sandbox: String,
}

impl Agent {
    pub fn new(name: &str, model_id: &str, reasoning_effort: &str, sandbox: &str) -> Self {
        Agent {
            name: name.into(),
            model_id: model_id.into(),
            reasoning_effort: reasoning_effort.into(),
            sandbox: sandbox.into(),
        }
    }

    fn command(&self, directory: &Path, last_message: &Path) -> Command {
        let mut command;
        if self.name == CODEX {
            command = process::command("codex");
            command.args(["exec", "--json", "--skip-git-repo-check"]);
            command.args(["--ignore-user-config", "-C"]).arg(directory);
            if self.sandbox == "container" {
                command.arg("--dangerously-bypass-approvals-and-sandbox");
            } else {
                command.args(["-s", "workspace-write"]);
            }
            command.args(["-m", &self.model_id]);
            command.args([
                "-c",
                &format!("model_reasoning_effort={}", self.reasoning_effort),
            ]);
            command.arg("-o").arg(last_message).arg("-");
        } else {
            command = process::command("claude");
            command.args(["--print", "--output-format", "stream-json", "--verbose"]);
            command.args(["--dangerously-skip-permissions", "--no-session-persistence"]);
            command.args([
                "--model",
                &self.model_id,
                "--effort",
                &self.reasoning_effort,
            ]);
        }
        command.current_dir(directory);
        command
    }

    /// Do one work order in `directory`, the workspace, with the brief on stdin. `scratch` is
    /// the work order's own directory outside the workspace: the tool's last message is read
    /// there, and the copy of its session file is kept there. `none` returns at once, with no
    /// model call.
    pub fn run(
        &self,
        brief: &str,
        directory: &Path,
        scratch: &Path,
        time_left: f64,
        on_line: &mut dyn FnMut(&str),
        on_action: &mut dyn FnMut(&Action),
    ) -> AgentRun {
        if self.name == NO_AGENT {
            return AgentRun {
                final_message: "No agent ran.".into(),
                stop_reason: "no_agent".into(),
                ..AgentRun::default()
            };
        }
        let last_message = scratch.join("last-message.txt");
        let mut run = AgentRun {
            stop_reason: "ended".into(),
            ..AgentRun::default()
        };
        let limit = Duration::from_secs_f64(time_left.max(0.0));
        let mut thread_id: Option<String> = None;
        let finished = run_streaming(
            self.command(directory, &last_message),
            brief,
            limit,
            |line| {
                on_line(line);
                let Ok(event) = serde_json::from_str::<Value>(line) else {
                    return;
                };
                let actions = if self.name == CODEX {
                    if event["type"] == "thread.started"
                        && let Some(id) = event["thread_id"].as_str()
                    {
                        thread_id = Some(id.to_string());
                    }
                    if event["type"] == "turn.completed" {
                        run.usage.add(&codex_usage(&event["usage"]));
                    }
                    codex_actions(&event)
                } else {
                    if event["type"] == "result" {
                        run.usage.add(&claude_usage(&event["usage"]));
                        run.final_message = text_of(&event["result"]);
                    }
                    claude_actions(&event)
                };
                for action in &actions {
                    run.actions += 1;
                    on_action(action);
                }
            },
        );
        match finished {
            Ok(finished) => {
                run.exit_code = finished.code;
                run.stderr_tail = finished.stderr_tail;
                if finished.timed_out {
                    run.stop_reason = "time_limit".into();
                } else if finished.code != Some(0) {
                    run.stop_reason = "tool_error".into();
                }
            }
            Err(error) => {
                run.stop_reason = "tool_error".into();
                run.stderr_tail = error.to_string();
            }
        }
        if self.name == CODEX {
            if let Ok(message) = fs::read_to_string(&last_message) {
                run.final_message = message;
                let _ = fs::remove_file(&last_message);
            }
            if let Some(id) = &thread_id
                && let Some(rollout) = find_rollout(&codex_sessions_dir(), id)
            {
                let kept = scratch.join(SESSION_FILE);
                if fs::copy(&rollout, &kept).is_ok() {
                    run.session_file = Some(kept.display().to_string());
                }
                if let Ok(text) = fs::read_to_string(&rollout)
                    && let Some(usage) = rollout_usage(&text)
                {
                    run.usage = usage;
                }
            }
        }
        run
    }
}
