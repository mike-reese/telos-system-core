//! claude-code: `claude --print --output-format stream-json`. Its session file is
//! `projects/<directory>/<session id>.jsonl` in its home, and each subagent it starts keeps one
//! more under `<session id>/subagents/`. Each assistant message in those files carries its final
//! token counts; the stream carries them only in its last event, `result`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use serde_json::json;

use super::{AgentTool, Mode, Session, Settings, ToolServerCommand, count, text_of};
use crate::agent::Action;
use crate::model::{SYSTEM_PROMPT, Usage};
use crate::process;

pub struct ClaudeCode;

/// The file of the tool servers, in the work order's own directory.
pub const MCP_CONFIG: &str = "mcp.json";

impl ClaudeCode {
    pub const NAME: &'static str = "claude-code";
}

impl AgentTool for ClaudeCode {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn command(
        &self,
        mode: Mode,
        settings: &Settings,
        directory: &Path,
        _last_message: &Path,
        tool_flags: &[String],
    ) -> Command {
        let mut command = process::command("claude");
        command.args(["--print", "--output-format", "stream-json", "--verbose"]);
        command.args([
            "--model",
            &settings.model_id,
            "--effort",
            &settings.reasoning_effort,
        ]);
        match mode {
            Mode::Work => {
                command.arg("--dangerously-skip-permissions");
                command.args(tool_flags);
            }
            Mode::Call => {
                command.args(["--tools", "", "--system-prompt", SYSTEM_PROMPT]);
            }
        }
        command.current_dir(directory);
        command
    }

    fn input(&self, _mode: Mode, text: &str) -> String {
        text.to_string()
    }

    /// claude reads its servers from a file: `mcp.json` in `scratch`, and no other server.
    fn tool_flags(
        &self,
        servers: &[ToolServerCommand],
        scratch: &Path,
    ) -> std::io::Result<Vec<String>> {
        let file = scratch.join(MCP_CONFIG);
        let servers: serde_json::Map<String, Value> = servers
            .iter()
            .map(|server| {
                let entry = json!({
                    "type": "stdio",
                    "command": server.command,
                    "args": server.args,
                });
                (server.name.clone(), entry)
            })
            .collect();
        let config = json!({"mcpServers": servers});
        fs::write(&file, serde_json::to_string_pretty(&config)?)?;
        Ok(vec![
            "--mcp-config".into(),
            file.display().to_string(),
            "--strict-mcp-config".into(),
        ])
    }

    fn read(&self, event: &Value, session: &mut Session) -> Vec<Action> {
        if session.id.is_none() {
            session.id = event["session_id"].as_str().map(str::to_string);
        }
        if event["type"] == "result" {
            session.usage.add(&usage(&event["usage"]));
            session.final_message = text_of(&event["result"]);
            if event["is_error"] == true {
                session.error = Some(if session.final_message.is_empty() {
                    "the tool reported an error".into()
                } else {
                    session.final_message.clone()
                });
            }
        }
        actions(event)
    }

    fn session_files(&self, id: &str) -> Vec<PathBuf> {
        find_session(&projects_dir(), id)
    }

    fn session_usage(&self, texts: &[String]) -> Option<Usage> {
        session_usage(texts)
    }
}

/// The input field that names what a claude tool call used.
const REFERENCE: &[&str] = &[
    "command",
    "file_path",
    "url",
    "path",
    "pattern",
    "query",
    "notebook_path",
];

/// The actions of one claude stream event.
pub fn actions(event: &Value) -> Vec<Action> {
    if event["type"] != "assistant" {
        return vec![];
    }
    let mut actions = vec![];
    for block in event["message"]["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("tool_use") => {
                let given = &block["input"];
                let reference = REFERENCE
                    .iter()
                    .find_map(|key| given.get(*key).map(text_of))
                    .unwrap_or_else(|| given.to_string());
                actions.push(Action::new(&text_of(&block["name"]), reference));
            }
            Some("text") => actions.push(Action::new("message", text_of(&block["text"]))),
            // The reasoning the tool gives, as codex gives its `reasoning` items. A block whose
            // text is empty adds nothing.
            Some("thinking") => {
                let text = text_of(&block["thinking"]);
                if !text.is_empty() {
                    actions.push(Action::new("reasoning", text));
                }
            }
            _ => {}
        }
    }
    actions
}

/// Where claude keeps its session files: `$CLAUDE_CONFIG_DIR/projects`, or
/// `~/.claude/projects`.
fn projects_dir() -> PathBuf {
    let home = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude")
        });
    home.join("projects")
}

/// The session files of one claude session under `dir`: `<directory>/<session id>.jsonl`, then
/// the file of each subagent in `<directory>/<session id>/subagents/`. Empty when there is none.
pub fn find_session(dir: &Path, session_id: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return vec![];
    };
    for entry in entries.flatten() {
        let main = entry.path().join(format!("{session_id}.jsonl"));
        if !main.is_file() {
            continue;
        }
        let mut subagents: Vec<PathBuf> =
            fs::read_dir(entry.path().join(session_id).join("subagents"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
                .collect();
        subagents.sort();
        let mut files = vec![main];
        files.append(&mut subagents);
        return files;
    }
    vec![]
}

/// The token counts of the session files of one claude session: each assistant message counted
/// once, at its last line, which holds its final counts. The files grow as the session runs, so
/// a session the time limit ended has them too. None when they hold no assistant message.
pub fn session_usage(texts: &[String]) -> Option<Usage> {
    let mut messages: HashMap<String, Usage> = HashMap::new();
    for text in texts {
        for row in text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        {
            if row["type"] != "assistant" {
                continue;
            }
            if let Some(id) = row["message"]["id"].as_str() {
                messages.insert(id.to_string(), usage(&row["message"]["usage"]));
            }
        }
    }
    if messages.is_empty() {
        return None;
    }
    let mut total = Usage::default();
    for counts in messages.values() {
        total.add(counts);
    }
    Some(total)
}

/// The counts of one claude `usage` object. Its `input_tokens` excludes the cache.
pub fn usage(usage: &Value) -> Usage {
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
