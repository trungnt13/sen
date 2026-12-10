//! Best-effort classification of shell reads by memory artifact.

use codex_protocol::MEMORIES_DIRECTORY;
use codex_protocol::parse_command::ParsedCommand;
use codex_shell_command::parse_command::parse_shell_script;

pub use crate::metrics::MEMORIES_USAGE_METRIC;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MemoriesUsageKind {
    MemoryMd,
    MemorySummary,
    RolloutSummaries,
    Skills,
}

impl MemoriesUsageKind {
    pub fn as_tag(self) -> &'static str {
        match self {
            Self::MemoryMd => "memory_md",
            Self::MemorySummary => "memory_summary",
            Self::RolloutSummaries => "rollout_summaries",
            Self::Skills => "skills",
        }
    }
}

pub fn memories_usage_from_command(command: &str) -> Vec<MemoriesUsageKind> {
    let commands = parse_shell_script(command);
    if commands
        .iter()
        .any(|command| matches!(command, ParsedCommand::Unknown { .. }))
    {
        return Vec::new();
    }

    commands
        .into_iter()
        .filter_map(|command| match command {
            ParsedCommand::Read { path, .. } => get_memory_usage(&path.to_string_lossy()),
            ParsedCommand::Search { path, .. } => path.as_deref().and_then(get_memory_usage),
            ParsedCommand::ListFiles { .. } | ParsedCommand::Unknown { .. } => None,
        })
        .collect()
}

fn get_memory_usage(path: &str) -> Option<MemoriesUsageKind> {
    let artifact = path
        .split(['/', '\\'])
        .skip_while(|component| *component != MEMORIES_DIRECTORY)
        .nth(1)?;
    match artifact {
        "MEMORY.md" => Some(MemoriesUsageKind::MemoryMd),
        "memory_summary.md" => Some(MemoriesUsageKind::MemorySummary),
        "rollout_summaries" => Some(MemoriesUsageKind::RolloutSummaries),
        "skills" => Some(MemoriesUsageKind::Skills),
        _ => None,
    }
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
