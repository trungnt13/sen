//! Built-in choice limits and selector guidance. Only these defaults follow a
//! model across runtimes; user policies match the full executing ID.

use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::openai_models::ReasoningEffort;

#[derive(Default)]
pub(super) struct Calibration {
    pub(super) floor: Option<&'static ReasoningEffort>,
    pub(super) opening_max_only: bool,
    pub(super) guidance: &'static str,
}

pub(super) fn calibration(slug: &str) -> Calibration {
    let id = NativeRuntime::for_model(slug).map_or(slug, |(_, id)| id);
    let mut policy = Calibration::default();
    if let Some(gpt) = id.strip_prefix("gpt-") {
        if gpt.ends_with("-astra") {
            policy.floor = Some(&ReasoningEffort::Low);
            policy.opening_max_only = true;
            policy.guidance = "Astra handles complex reasoning. Reserve deeper effort for unresolved trade-offs, not routine execution.\n";
        } else if gpt.ends_with("-sol") {
            policy.floor = Some(&ReasoningEffort::Medium);
            policy.opening_max_only = true;
            policy.guidance = "Sol handles everyday coding. Distinguish implementing a settled design from diagnosing its failure.\n";
        } else if gpt.ends_with("-terra") {
            policy.floor = Some(&ReasoningEffort::High);
            policy.guidance = "Terra is suited to visual and computer-use work. Distinguish reading visible state from inferring hidden causes.\n";
        }
        return policy;
    }

    // Only versions checked on bounded, fully specified execution and state tracing.
    policy.guidance = match id {
        "opus-5-6" | "claude-opus-5-6" => {
            "Opus can handle complex work. A simple follow-up does not inherit the difficulty of the earlier design decision.\n"
        }
        "sonnet-5-6" | "claude-sonnet-5-6" => {
            "Sonnet handles routine implementation. Distinguish following explicit rules from deciding how conflicting requirements interact.\n"
        }
        "claude-haiku-5-5" => {
            "Haiku handles focused tasks with explicit rules. Reassess when the task expands beyond the supplied facts.\n"
        }
        "gemini-4-neon" => {
            "Neon can trace small, fully specified state changes. Distinguish tracing given rules from reconstructing missing rules or resolving ambiguous evidence.\n"
        }
        _ => return policy,
    };
    policy.floor = Some(&ReasoningEffort::Low);
    policy
}
