use codex_config::System1Config;
use codex_protocol::openai_models::ReasoningEffort;
use std::sync::LazyLock;

#[derive(Clone, Copy)]
pub(super) enum Tier {
    Frontier,
    Workhorse,
    CostEffective,
}

impl Tier {
    pub(super) fn for_model(slug: &str) -> Option<Self> {
        let id = System1Config::policy_model_id(slug);
        match id.split_once('-')? {
            ("gpt", version) if version.ends_with("-astra") => Some(Self::Frontier),
            ("gpt", version) if version.ends_with("-sol") => Some(Self::Workhorse),
            ("gpt", version) if version.ends_with("-terra") || version.ends_with("-luna") => {
                Some(Self::CostEffective)
            }
            ("gemini", version) if version.ends_with("-neon") => Some(Self::Frontier),
            ("opus" | "fable", _) => Some(Self::Frontier),
            ("sonnet", _) => Some(Self::Workhorse),
            ("haiku", _) => Some(Self::CostEffective),
            _ => None,
        }
    }

    pub(super) fn floor(self) -> &'static ReasoningEffort {
        match self {
            Self::Frontier => &ReasoningEffort::Low,
            Self::Workhorse => &ReasoningEffort::Medium,
            Self::CostEffective => &ReasoningEffort::High,
        }
    }

    pub(super) fn description<'a>(
        self,
        config: &'a System1Config,
        effort: &ReasoningEffort,
    ) -> &'a str {
        use ReasoningEffort::*;
        // Only replace built-in text. Keep custom descriptions and lower levels
        // explicitly enabled below the tier floor.
        static DEFAULTS: LazyLock<System1Config> = LazyLock::new(System1Config::default);
        let configured = config.effort_description(effort).expect("ordinary effort");
        if Some(configured) != DEFAULTS.effort_description(effort) {
            return configured;
        }
        match (self, effort) {
            (Self::Frontier, Low) => {
                "Routine engineering, code comprehension, localized refactoring, straightforward implementation or bounded debugging. Some judgment is fine when the approach and checks are clear."
            }
            (Self::Frontier, Medium) => {
                "Normal engineering requiring independent judgment. Choose an approach, reason through dependencies, implement and verify a change."
            }
            (Self::Frontier, High) => {
                "Difficult debugging or architecture. Distinguish competing causes, design across components or resolve conflicting requirements."
            }
            (Self::Frontier, XHigh) => {
                "Deep uncertainty, subtle failures or consequential design trade-offs where ordinary expert analysis may miss a critical interaction."
            }
            (Self::Frontier, Max) => {
                "Exceptional problems requiring original insight or rare expertise. Reserve for decisions where deeper reasoning could overturn the approach."
            }
            (Self::Workhorse, Medium) => {
                "Routine execution, code comprehension, bounded debugging and local edits with a clear approach and verification criteria."
            }
            (Self::Workhorse, High) => {
                "Independent engineering work. Investigate unfamiliar code, develop a solution, implement across dependencies and assess correctness."
            }
            (Self::Workhorse, XHigh) => {
                "Difficult debugging or architecture involving competing explanations, subtle invariants or interacting constraints."
            }
            (Self::Workhorse, Max) => {
                "Exceptional research or deeply ambiguous design decisions where resolving uncertainty could change the entire solution."
            }
            (Self::CostEffective, High) => {
                "Routine through substantive engineering. Follow a plan, debug bounded failures, implement ordinary changes and verify results."
            }
            (Self::CostEffective, XHigh) => {
                "Difficult debugging, multi-component design or ambiguous evidence. Trace interactions and check assumptions before committing to a solution."
            }
            (Self::CostEffective, Max) => {
                "Exceptional research or complex architecture with consequential unresolved trade-offs that require reasoning beyond established methods."
            }
            _ => configured,
        }
    }
}
