//! Regression coverage for the active memory root in shell usage telemetry.

use super::MemoriesUsageKind;
use super::memories_usage_from_command;
use pretty_assertions::assert_eq;

#[test]
fn classifies_reads_in_the_active_memory_root() {
    for (reader, root) in [
        ("cat", "/tmp/.codex/memories_v2"),
        ("Get-Content", r"C:\Users\test\.codex\memories_v2"),
    ] {
        let command = format!(
            "{reader} '{root}/memory_summary.md' && {reader} '{root}/rollout_summaries/thread.md'"
        );
        assert_eq!(
            memories_usage_from_command(&command),
            vec![
                MemoriesUsageKind::MemorySummary,
                MemoriesUsageKind::RolloutSummaries
            ],
            "memory root: {root}"
        );
    }
}

#[test]
fn classifies_active_reads_in_a_script_that_also_reads_legacy_memories() {
    let command = "cat /tmp/.codex/memories/MEMORY.md \
        && sed -n '1,20p' /tmp/.codex/memories_v2/rollout_summaries/thread.md \
        && cat /tmp/.codex/memories/raw_memories.md \
        && cat /tmp/.codex/memories_v2/skills/testing/SKILL.md";
    assert_eq!(
        memories_usage_from_command(command),
        vec![
            MemoriesUsageKind::RolloutSummaries,
            MemoriesUsageKind::Skills
        ],
    );
}
