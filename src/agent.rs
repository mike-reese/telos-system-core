//! The inner loop: the agent tool does one work order in its own directory.
//!
//! The brief goes to the tool on stdin. Every line of the tool's event stream is handed on raw,
//! and each tool call is also handed on as one normalized action: the tool, and the command,
//! file, or address it used. The run ends when the tool exits or when the time is up. The tool's
//! own session file is kept beside the brief, and its token counts come from that file, so a
//! run the time limit ended still reports what it spent. With the system's tool servers, the
//! tool gets the flags that start them.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde::Serialize;

use crate::model::Usage;
use crate::tools::{self, AgentTool, Mode, NO_AGENT, Settings, ToolServerCommand};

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
    pub(crate) fn new(tool: &str, reference: impl Into<String>) -> Self {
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
    /// The tool's own id of the session: claude's session id, or codex's thread id.
    pub session_id: Option<String>,
    /// `ended`, `time_limit`, `tool_error`, or `no_agent`.
    pub stop_reason: String,
    /// Everything the tool wrote to stderr.
    pub stderr: String,
    /// The copy of the tool's own session file beside the brief, when the tool kept one.
    pub session_file: Option<String>,
}

/// The name of the session file's copy in the work order's own directory.
pub const SESSION_FILE: &str = "session.jsonl";

/// The agent of the configuration: no tool, or the adapter of the tool `agent_harness` names.
pub struct Agent {
    pub name: String,
    tool: Option<Arc<dyn AgentTool>>,
    settings: Settings,
}

impl Agent {
    pub fn new(tool: Option<Arc<dyn AgentTool>>, settings: Settings) -> Self {
        Agent {
            name: tool.as_ref().map_or(NO_AGENT, |t| t.name()).to_string(),
            tool,
            settings,
        }
    }

    /// Do one work order in `directory`, the workspace, with the brief on stdin. `scratch` is
    /// the work order's own directory outside the workspace: the tool's last message is read
    /// there, and the copy of its session file is kept there. `tools` are the system's tool
    /// servers the agent gets, none or more. The session's id goes to `on_session` once the
    /// tool's stream names it. `none` returns at once, with no model call.
    #[allow(clippy::too_many_arguments)]
    pub fn run(
        &self,
        brief: &str,
        directory: &Path,
        scratch: &Path,
        time_left: f64,
        tools: &[ToolServerCommand],
        on_line: &mut dyn FnMut(&str),
        on_action: &mut dyn FnMut(&Action),
        on_session: &mut dyn FnMut(&str),
    ) -> AgentRun {
        let Some(tool) = &self.tool else {
            return AgentRun {
                final_message: "No agent ran.".into(),
                stop_reason: "no_agent".into(),
                ..AgentRun::default()
            };
        };
        let flags = if tools.is_empty() {
            vec![]
        } else {
            match tool.tool_flags(tools, scratch) {
                Ok(flags) => flags,
                Err(error) => {
                    return AgentRun {
                        stop_reason: "tool_error".into(),
                        stderr: format!("the tool servers' flags: {error}"),
                        ..AgentRun::default()
                    };
                }
            }
        };
        let session = tools::run(
            tool.as_ref(),
            Mode::Work,
            &self.settings,
            brief,
            directory,
            &scratch.join("last-message.txt"),
            &flags,
            time_left,
            on_line,
            on_action,
            on_session,
        );
        let mut run = AgentRun {
            final_message: session.final_message,
            usage: session.usage,
            actions: session.actions,
            exit_code: session.exit_code,
            session_id: session.id,
            stop_reason: session.stop_reason,
            stderr: session.stderr,
            session_file: None,
        };
        if let Some(file) = &session.file {
            let kept = scratch.join(SESSION_FILE);
            if fs::copy(file, &kept).is_ok() {
                run.session_file = Some(kept.display().to_string());
            }
        }
        run
    }
}
