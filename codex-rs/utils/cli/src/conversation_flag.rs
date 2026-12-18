//! Config overrides for dedicated headless conversation flags.

use crate::CliConfigOverrides;
use toml::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ConversationFlag {
    pub key: &'static str,
    pub usage: &'static str,
}

impl ConversationFlag {
    pub const APPROVALS_REVIEWER: Self = Self {
        key: "approvals_reviewer",
        usage: "--approvals-reviewer <VALUE>",
    };
    pub const SERVICE_TIER: Self = Self {
        key: "service_tier",
        usage: "--service-tier <TIER>",
    };
    pub const WEB_SEARCH: Self = Self {
        key: "web_search",
        usage: "--web-search <MODE>",
    };
    pub const SUBAGENTS: Self = Self {
        key: "agents.enabled",
        usage: "--subagents or --no-subagents",
    };
    pub const EFFORT: Self = Self {
        key: "model_reasoning_effort",
        usage: "--effort <LEVEL>",
    };
    pub const REASONING_SUMMARY: Self = Self {
        key: "model_reasoning_summary",
        usage: "--reasoning-summary <VALUE>",
    };
    pub const VERBOSITY: Self = Self {
        key: "model_verbosity",
        usage: "--verbosity <VALUE>",
    };

    pub fn apply(self, cli: &mut CliConfigOverrides, value: Option<Value>) {
        if let Some(value) = value {
            cli.raw_overrides.push(format!("{}={value}", self.key));
        }
    }
}
