use std::borrow::Cow;
use std::fmt::Write;
use std::sync::Arc;

use crate::JsonSchema;

pub const WAIT_REASON_DESCRIPTION: &str = "What you are waiting for and what work you should resume after an interruption. At most 500 characters; use an empty string to omit the reason context. Continuation guidance is still returned.";

#[derive(Clone, PartialEq)]
pub struct WaitReason(String);

pub enum WaitReminder {
    Interrupted,
    Returned,
}

impl WaitReason {
    pub const MAX_CHARS: usize = 500;
    pub const THREAD_CONTEXT_BYTES: usize = 512 - "…".len();

    pub fn new(reason: &str) -> Result<Self, String> {
        let reason = reason.trim();
        if reason.chars().count() > Self::MAX_CHARS {
            return Err(
                "reason must be at most 500 characters after trimming whitespace".to_string(),
            );
        }
        Ok(Self(reason.to_string()))
    }

    // Bound the variable part of Desktop guidance without loading a tokenizer.
    // Charge the JSON representation, not the unescaped UTF-8 length.
    pub fn thread_context(&self, remaining: &mut usize) -> Cow<'_, Self> {
        for (index, ch) in self.0.char_indices() {
            let cost = match ch {
                '"' | '\\' => 2,
                '\0'..='\x1f' => 6,
                _ => ch.len_utf8(),
            };
            if cost > *remaining {
                *remaining = 0;
                return Cow::Owned(Self(format!("{}…", &self.0[..index])));
            }
            *remaining -= cost;
        }
        Cow::Borrowed(self)
    }

    pub fn quoted(&self) -> Option<serde_json::Value> {
        (!self.0.is_empty()).then(|| serde_json::Value::String(self.0.clone()))
    }

    pub fn len_chars(&self) -> usize {
        self.0.chars().count()
    }

    pub fn reminder(&self, wait_tool: &str, outcome: WaitReminder) -> String {
        let mut guidance = match outcome {
            WaitReminder::Interrupted => format!(
                "Your {wait_tool} call was interrupted by new input.\n\nResponse to user input and understand the intention to determine whether the new input cancels, pauses, replaces, or otherwise changes the pending task. A status question alone does not cancel or pause it."
            ),
            WaitReminder::Returned => format!("Your {wait_tool} call returned."),
        };
        guidance.push_str(&format!(
            "\n\nIf the task should continue, check whether the awaited work is complete or blocked. If it remains pending, give any status update as commentary, then call {wait_tool} again with valid current arguments. Do not end the turn merely because you answered a status question or a delegated agent is still working."
        ));
        self.append_context(&mut guidance, "\n\nReason for waiting (quoted context)");
        guidance
    }

    pub fn append_context(&self, guidance: &mut String, label: &str) {
        if let Some(reason) = self.quoted() {
            let _ = write!(guidance, "{label}: {reason}");
        }
    }
}

pub fn require_wait_reason(parameters: &mut JsonSchema) {
    Arc::make_mut(parameters.properties.get_or_insert_default()).insert(
        "reason".to_string(),
        JsonSchema::string(Some(WAIT_REASON_DESCRIPTION.to_string())),
    );
    let mut required = parameters.required.take().unwrap_or_default().into_vec();
    if !required.iter().any(|name| name == "reason") {
        required.push("reason".to_string());
    }
    parameters.required = Some(required.into_boxed_slice());
}
