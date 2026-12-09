use serde::Serialize;

#[derive(Serialize)]
pub struct GuardianV2Event {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: Option<String>,
    pub model: Option<String>,
    pub occurred_at_ms: u64,
    #[serde(flatten)]
    pub kind: GuardianV2EventKind,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum GuardianV2EventKind {
    Classification {
        guardian_context_mode: &'static str,
        outcome: &'static str,
        risk_level: Option<&'static str>,
        duration_ms: u64,
        classifier_turn_id: Option<String>,
    },
    FastDecision {
        decision: &'static str,
    },
}
