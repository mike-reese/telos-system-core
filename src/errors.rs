//! How a prompt's loop ends.

use std::fmt;

/// The status of an ended loop, as the terminal record says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Completed,
    Truncated,
    Failed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Completed => "completed",
            Status::Truncated => "truncated",
            Status::Failed => "failed",
        }
    }
}

/// The end of one prompt's loop: its status, its stop reason, and a detail.
#[derive(Debug, Clone)]
pub struct LoopEnd {
    pub status: Status,
    pub stop_reason: String,
    pub detail: String,
}

impl LoopEnd {
    pub fn completed(reason: &str, detail: impl Into<String>) -> Self {
        Self {
            status: Status::Completed,
            stop_reason: reason.into(),
            detail: detail.into(),
        }
    }

    /// A bound ended the loop before the goal was met: a time limit, a rule, a stop.
    pub fn truncated(reason: &str, detail: impl Into<String>) -> Self {
        Self {
            status: Status::Truncated,
            stop_reason: reason.into(),
            detail: detail.into(),
        }
    }

    /// An error the system controls: a tool, the store, or a reply that never passed.
    pub fn failed(reason: &str, detail: impl Into<String>) -> Self {
        Self {
            status: Status::Failed,
            stop_reason: reason.into(),
            detail: detail.into(),
        }
    }
}

impl fmt::Display for LoopEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.stop_reason, self.detail)
    }
}

impl std::error::Error for LoopEnd {}

pub type Result<T> = std::result::Result<T, LoopEnd>;

/// A model reply that does not pass the step's check. The message says why.
#[derive(Debug, Clone)]
pub struct ReplyInvalid(pub String);

impl fmt::Display for ReplyInvalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Shorthand for a reply check that fails.
pub fn invalid<T>(message: impl Into<String>) -> std::result::Result<T, ReplyInvalid> {
    Err(ReplyInvalid(message.into()))
}

/// A configuration that does not build a system.
#[derive(Debug, Clone)]
pub struct BuildError(pub String);

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BuildError {}
