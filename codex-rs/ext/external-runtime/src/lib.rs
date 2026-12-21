//! Run native Antigravity, Claude Code, and Cursor sessions.
//! Callers serialize turns and provide each runtime's tool boundary.

mod agy;
mod claude;
mod claude_owner;
mod claude_steering;
mod cleanup;
mod cursor;
mod frames;
mod process;

pub use agy::AgyOptions;
pub use agy::AgyRuntime;
pub use claude::ClaudeOptions;
pub use claude::ClaudeSession;
pub use claude::ClaudeSessionKind;
pub use claude::validate_prompt as validate_claude_prompt;
pub use claude_owner::ClaudeContinuation;
pub use claude_owner::ClaudeEffortChange;
pub use claude_owner::ClaudeRuntime;
pub use claude_steering::ClaudeSteering;
pub use claude_steering::ClaudeSteeringReceiver;
pub use cursor::CursorEffortRejected;
pub use cursor::CursorOptions;
pub use cursor::CursorReplay;
pub use cursor::CursorResume;
pub use cursor::CursorRuntime;

use serde_json::Value;

#[derive(Clone)]
pub enum Prompt {
    Text(String),
    Blocks(Vec<InputBlock>),
}

#[derive(Clone)]
pub enum InputBlock {
    Text { text: String },
    Image { mime_type: String, data: String },
}

/// A failed turn that the native CLI closed at a confirmed idle boundary, so the session
/// stays resumable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalTurnFailure {
    Authentication,
    UsageLimit,
}

impl std::fmt::Display for ExternalTurnFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Authentication => formatter.write_str("Native authentication is required"),
            Self::UsageLimit => formatter.write_str("Native usage limit reached"),
        }
    }
}

impl std::error::Error for ExternalTurnFailure {}

pub struct NativeRunFailed {
    message: String,
    result: Value,
}

impl NativeRunFailed {
    fn new(message: impl Into<String>, result: Value) -> Self {
        Self {
            message: message.into(),
            result,
        }
    }

    pub fn result(&self) -> &Value {
        &self.result
    }
}

impl std::fmt::Display for NativeRunFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::fmt::Debug for NativeRunFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, formatter)
    }
}

impl std::error::Error for NativeRunFailed {}

pub struct ExternalTurnOutcome {
    pub result: Option<Value>,
    pub interrupted: bool,
    /// Number of steering submissions retained by the runtime, excluding confirmed withdrawals.
    pub submitted_steering_count: usize,
    pub failure: Option<ExternalTurnFailure>,
}
