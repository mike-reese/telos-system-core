//! codex-cli: `codex exec --json`. Its session file is the rollout of the thread, and the
//! running total of the rollout's last `token_count` event is what the session spent.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use super::{AgentTool, Mode, Session, Settings, ToolServerCommand, count, text_of};
use crate::agent::Action;
use crate::model::{SYSTEM_PROMPT, Usage};
use crate::process;

pub struct CodexCli;

impl CodexCli {
    pub const NAME: &'static str = "codex-cli";
}

impl AgentTool for CodexCli {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn command(
        &self,
        mode: Mode,
        settings: &Settings,
        directory: &Path,
        last_message: &Path,
        tool_flags: &[String],
    ) -> Command {
        let mut command = process::command("codex");
        command.args(["exec", "--json", "--skip-git-repo-check"]);
        command.args(["--ignore-user-config", "-C"]).arg(directory);
        if settings.sandbox == "container" {
            command.arg("--dangerously-bypass-approvals-and-sandbox");
        } else if mode == Mode::Work {
            command.args(["-s", "workspace-write"]);
        } else {
            command.args(["-s", "read-only"]);
        }
        command.args(["-m", &settings.model_id]);
        command.args([
            "-c",
            &format!("model_reasoning_effort={}", settings.reasoning_effort),
        ]);
        if mode == Mode::Work {
            command.args(tool_flags);
        }
        command.arg("-o").arg(last_message).arg("-");
        command.current_dir(directory);
        command
    }

    fn input(&self, mode: Mode, text: &str) -> String {
        match mode {
            Mode::Work => text.to_string(),
            Mode::Call => format!("{SYSTEM_PROMPT}\n\n{text}"),
        }
    }

    /// codex runs with `--ignore-user-config`, so each server comes as two `-c` overrides: its
    /// command and its arguments, each a TOML value.
    fn tool_flags(
        &self,
        servers: &[ToolServerCommand],
        _scratch: &Path,
    ) -> std::io::Result<Vec<String>> {
        let mut flags = vec![];
        for server in servers {
            let name = &server.name;
            let command = serde_json::to_string(&server.command.display().to_string())?;
            let args = serde_json::to_string(&server.args)?;
            flags.extend([
                "-c".into(),
                format!("mcp_servers.{name}.command={command}"),
                "-c".into(),
                format!("mcp_servers.{name}.args={args}"),
            ]);
        }
        Ok(flags)
    }

    fn read(&self, event: &Value, session: &mut Session) -> Vec<Action> {
        if session.id.is_none() {
            session.id = thread_id(event);
        }
        if event["type"] == "turn.completed" {
            session.usage.add(&usage(&event["usage"]));
        }
        actions(event)
    }

    fn session_files(&self, id: &str) -> Vec<PathBuf> {
        find_rollout(&sessions_dir(), id).into_iter().collect()
    }

    fn session_usage(&self, texts: &[String]) -> Option<Usage> {
        texts.first().and_then(|text| rollout_usage(text))
    }
}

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

/// The actions of one codex event line.
pub fn actions(event: &Value) -> Vec<Action> {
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

/// The thread id a codex `thread.started` event names.
pub fn thread_id(event: &Value) -> Option<String> {
    (event["type"] == "thread.started")
        .then(|| event["thread_id"].as_str().map(str::to_string))
        .flatten()
}

/// Where codex keeps its session files: `$CODEX_HOME/sessions`, or `~/.codex/sessions`.
fn sessions_dir() -> PathBuf {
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
            total.is_object().then(|| usage(total))
        })
}

/// The counts of one codex `usage` object.
pub fn usage(usage: &Value) -> Usage {
    Usage {
        input_tokens: count(usage, "input_tokens"),
        cached_input_tokens: count(usage, "cached_input_tokens"),
        cache_write_tokens: count(usage, "cache_write_input_tokens"),
        output_tokens: count(usage, "output_tokens"),
        reasoning_tokens: count(usage, "reasoning_output_tokens"),
    }
}
