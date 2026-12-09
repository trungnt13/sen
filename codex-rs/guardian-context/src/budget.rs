pub const DEFAULT_MAX_INPUT_TOKENS: usize = 128_000;

#[derive(
    Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ElasticSection {
    TranscriptMessages,
    TranscriptTools,
    TranscriptSelectedExecResults,
    TranscriptAudio,
    #[serde(alias = "root_messages")]
    RootConversationMessages,
    #[serde(alias = "retained_instructions")]
    RetainedUserInstructions,
    #[serde(alias = "user_answers")]
    TrustedUserAnswers,
    #[serde(alias = "sender_messages")]
    SenderUserMessages,
    #[serde(
        alias = "tool_descriptions",
        alias = "planned_action_tool_descriptions"
    )]
    PlannedAction,
    PreviousReviews,
    TrustedTools,
    TrustedSkills,
    #[serde(alias = "images")]
    TranscriptImages,
    #[serde(alias = "repl_evidence")]
    NodeReplEvidence,
    PermissionContext,
}

impl ElasticSection {
    const ALL: &[Self] = &[
        Self::TranscriptMessages,
        Self::TranscriptTools,
        Self::TranscriptSelectedExecResults,
        Self::TranscriptAudio,
        Self::RootConversationMessages,
        Self::RetainedUserInstructions,
        Self::TrustedUserAnswers,
        Self::SenderUserMessages,
        Self::PlannedAction,
        Self::PreviousReviews,
        Self::TrustedTools,
        Self::TrustedSkills,
        Self::TranscriptImages,
        Self::NodeReplEvidence,
        Self::PermissionContext,
    ];
}

/// Per-group elastic limits, validated when decoded; not an activation switch.
/// Entry caps apply to required and optional supporting text; exact actions stay whole.
/// Omitted groups use the synchronous entry caps,
/// reserving one capped entry as their minimum. Selected exec results and audio use their
/// dedicated groups only when configured.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElasticBudgetConfig {
    /// Exact nested Code Mode names selected by the host for the exec result reservation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_exec_tool_names: Vec<String>,
    #[serde(default)]
    pub sections: std::collections::BTreeMap<ElasticSection, ElasticSectionLimits>,
}

/// Section reservation, allocation ceiling and per-entry text allowance.
/// The minimum funds either priority, choosing Required records first. Unused
/// capacity is shared between sections up to each maximum, with both priorities eligible.
/// Preparation must cap text entries once, including framing and omission markers,
/// before measuring demand. Entries that fit keep their original representation.
/// A logical entry can span multiple bounded text parts at delivery.
/// Exact actions use protected global space. Opaque native payloads and images stay
/// whole and use section/global space rather than the text entry cap.
/// Effective section minimums stay fixed and must sum to DEFAULT_MAX_INPUT_TOKENS.
/// Admission fails if their demand-capped reservations cannot fit after crediting
/// complete selected duplicates. Only the headroom between each minimum and
/// maximum is scaled to the remaining budget.
/// Actual request admission still accounts for history, framing and exact actions.
/// The shared recorder also uses the retained-instructions entry limit.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ElasticSectionLimits {
    min_total_section_tokens: usize,
    max_section_entry_tokens: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_total_section_tokens: Option<usize>,
}

impl ElasticSectionLimits {
    /// A section must reserve room for at least one capped entry, which can span text parts.
    pub fn new(
        min_total_section_tokens: usize,
        max_section_entry_tokens: usize,
    ) -> Result<Self, ElasticSectionLimitsError> {
        if min_total_section_tokens == 0 || max_section_entry_tokens == 0 {
            return Err(ElasticSectionLimitsError::ZeroTokens);
        }
        if max_section_entry_tokens > min_total_section_tokens {
            return Err(ElasticSectionLimitsError::EntryExceedsMinimum);
        }
        Ok(Self {
            min_total_section_tokens,
            max_section_entry_tokens,
            max_total_section_tokens: None,
        })
    }

    /// Sets the section's allocation ceiling.
    /// Absence leaves the global request budget as the upper bound.
    pub fn with_max_total_section_tokens(
        mut self,
        maximum: usize,
    ) -> Result<Self, ElasticSectionLimitsError> {
        if maximum < self.min_total_section_tokens {
            return Err(ElasticSectionLimitsError::MaximumBelowMinimum);
        }
        self.max_total_section_tokens = Some(maximum);
        Ok(self)
    }

    pub fn max_total_section_tokens(self) -> Option<usize> {
        self.max_total_section_tokens
    }

    pub fn min_total_section_tokens(self) -> usize {
        self.min_total_section_tokens
    }

    pub fn max_section_entry_tokens(self) -> usize {
        self.max_section_entry_tokens
    }
}

impl<'de> serde::Deserialize<'de> for ElasticSectionLimits {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            min_total_section_tokens: usize,
            max_section_entry_tokens: usize,
            max_total_section_tokens: Option<usize>,
        }

        let fields = Fields::deserialize(deserializer)?;
        let limits = Self::new(
            fields.min_total_section_tokens,
            fields.max_section_entry_tokens,
        )
        .map_err(serde::de::Error::custom)?;
        fields
            .max_total_section_tokens
            .map_or(Ok(limits), |maximum| {
                limits.with_max_total_section_tokens(maximum)
            })
            .map_err(serde::de::Error::custom)
    }
}

/// Invalid elastic limits cannot enter preparation through construction or decoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ElasticSectionLimitsError {
    ZeroTokens,
    EntryExceedsMinimum,
    MaximumBelowMinimum,
}

impl std::fmt::Display for ElasticSectionLimitsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ZeroTokens => {
                formatter.write_str("elastic section token limits must be greater than zero")
            }
            Self::EntryExceedsMinimum => formatter
                .write_str("min_total_section_tokens must be at least max_section_entry_tokens"),
            Self::MaximumBelowMinimum => formatter
                .write_str("max_total_section_tokens must be at least min_total_section_tokens"),
        }
    }
}

impl std::error::Error for ElasticSectionLimitsError {}

/// Size of section evidence, excluding enclosing message serialization overhead.

pub fn elastic_sender_text_entry_bytes(tokens: usize) -> usize {
    tokens.saturating_mul(4)
}

impl ElasticBudgetConfig {
    pub fn section_limits(&self, section: ElasticSection) -> ElasticSectionLimits {
        self.sections.get(&section).cloned().unwrap_or_else(|| {
            ElasticSectionLimits::new(0, DEFAULT_MAX_INPUT_TOKENS)
                .unwrap_or_else(|_| unreachable!())
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        Ok(())
    }
}
