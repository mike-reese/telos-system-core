//! The agent tools. Each is one adapter, chosen by the control `agent_harness` in the
//! composition root, the way a form is chosen for a slot. An adapter holds all that differs from
//! one tool to another: the command of a work order and of a model call, the event stream it
//! writes, the actions and the last message in that stream, its own session file, and the flags
//! that give a work order the system's tool servers.
//!
//! The token counts come from the tool's session file. The tool writes it while it works, so a
//! session the time limit ended still reports what it spent up to its last response. The counts
//! the stream reports stand only when the tool kept no session file.

pub mod claude;
pub mod codex;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use crate::agent::Action;
use crate::model::Usage;
use crate::process::run_streaming;

pub use claude::ClaudeCode;
pub use codex::CodexCli;

/// The value of `agent_harness` with which no agent runs and no step calls a model.
pub const NO_AGENT: &str = "none";

/// What one run of a tool is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A work order: the tool works in the workspace with every tool it has.
    Work,
    /// One model call of a learned step: no tool, one reply.
    Call,
}

/// The system's tool server as an agent tool starts it: the server `name`, which is `command`
/// run with `args` and speaks MCP on its stdin and stdout.
#[derive(Debug, Clone)]
pub struct ToolServerCommand {
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
}

/// The controls every command of a tool reads.
#[derive(Debug, Clone)]
pub struct Settings {
    pub model_id: String,
    pub reasoning_effort: String,
    /// `container`: the container is the sandbox; the tool runs without one of its own.
    pub sandbox: String,
}

/// One agent tool: the adapter between the system and the tool's own command line.
pub trait AgentTool: Send + Sync {
    /// The value of the control `agent_harness` that selects this tool.
    fn name(&self) -> &'static str;
    /// The command of one run in `directory`. A tool that writes its last message to a file
    /// writes it to `last_message`. `tool_flags` are the flags of `tool_flags`, or none.
    fn command(
        &self,
        mode: Mode,
        settings: &Settings,
        directory: &Path,
        last_message: &Path,
        tool_flags: &[String],
    ) -> Command;
    /// The flags that give a work order the system's tool servers. A tool that reads its
    /// servers from a file gets the file written into `scratch`.
    fn tool_flags(
        &self,
        servers: &[ToolServerCommand],
        scratch: &Path,
    ) -> std::io::Result<Vec<String>>;
    /// The text on stdin: the brief of a work order, or the prompt of a call.
    fn input(&self, mode: Mode, text: &str) -> String;
    /// One event of the stream: what it tells of the session, and the actions it holds.
    fn read(&self, event: &Value, session: &mut Session) -> Vec<Action>;
    /// The tool's own session files for the session `id`, the main one first. Empty when the
    /// tool kept none.
    fn session_files(&self, id: &str) -> Vec<PathBuf>;
    /// The token counts in the texts of the session files, or None when they hold none.
    fn session_usage(&self, texts: &[String]) -> Option<Usage>;
}

/// One run of a tool, as it ended.
#[derive(Debug, Clone, Default)]
pub struct Session {
    /// The id the tool gave the session in its stream.
    pub id: Option<String>,
    pub final_message: String,
    /// An error the tool reported, or the reason it did not start.
    pub error: Option<String>,
    pub usage: Usage,
    pub actions: usize,
    /// The text of each `reasoning` action of the stream, in order.
    pub reasoning: Vec<String>,
    pub exit_code: Option<i32>,
    /// `ended`, `time_limit`, or `tool_error`.
    pub stop_reason: String,
    /// Everything the tool wrote to stderr.
    pub stderr: String,
    /// The tool's own session file, where the tool keeps it.
    pub file: Option<PathBuf>,
}

impl Session {
    /// One line of the tool's stream: what it tells of the session, and its actions, counted,
    /// with the text of each `reasoning` action kept in order. A line that is not JSON holds
    /// none.
    pub fn read_line(&mut self, tool: &dyn AgentTool, line: &str) -> Vec<Action> {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return vec![];
        };
        let actions = tool.read(&event, self);
        for action in &actions {
            self.actions += 1;
            if action.tool == "reasoning" {
                self.reasoning.push(action.reference.clone());
            }
        }
        actions
    }
}

pub(crate) fn count(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

pub(crate) fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Run `tool` once in `directory`, with `input` on stdin, for at most `time_left` seconds. Each
/// line of the stream goes to `on_line` as it comes, each action to `on_action`, and the
/// session's id to `on_session` once the stream names it.
#[allow(clippy::too_many_arguments)]
pub fn run(
    tool: &dyn AgentTool,
    mode: Mode,
    settings: &Settings,
    input: &str,
    directory: &Path,
    last_message: &Path,
    tool_flags: &[String],
    time_left: f64,
    on_line: &mut dyn FnMut(&str),
    on_action: &mut dyn FnMut(&Action),
    on_session: &mut dyn FnMut(&str),
) -> Session {
    let mut session = Session {
        stop_reason: "ended".into(),
        ..Session::default()
    };
    let limit = Duration::from_secs_f64(time_left.max(0.0));
    let finished = run_streaming(
        tool.command(mode, settings, directory, last_message, tool_flags),
        &tool.input(mode, input),
        limit,
        |line| {
            on_line(line);
            let named = session.id.is_some();
            for action in session.read_line(tool, line) {
                on_action(&action);
            }
            if let (false, Some(id)) = (named, &session.id) {
                on_session(id);
            }
        },
    );
    match finished {
        Ok(finished) => {
            session.exit_code = finished.code;
            session.stderr = finished.stderr;
            if finished.timed_out {
                session.stop_reason = "time_limit".into();
            } else if finished.code != Some(0) {
                session.stop_reason = "tool_error".into();
            }
        }
        Err(error) => {
            session.stop_reason = "tool_error".into();
            session.stderr = error.to_string();
            session.error = Some(error.to_string());
        }
    }
    if let Ok(message) = fs::read_to_string(last_message) {
        session.final_message = message;
        let _ = fs::remove_file(last_message);
    }
    if let Some(id) = session.id.clone() {
        let files = tool.session_files(&id);
        let texts: Vec<String> = files
            .iter()
            .filter_map(|file| fs::read_to_string(file).ok())
            .collect();
        if let Some(usage) = tool.session_usage(&texts) {
            session.usage = usage;
        }
        session.file = files.into_iter().next();
    }
    session
}
