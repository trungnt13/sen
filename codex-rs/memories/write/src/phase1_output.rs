use codex_secrets::redact_secrets;
use codex_utils_output_truncation::TruncationPolicy;
use codex_utils_output_truncation::truncate_text;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StageOneOutput {
    pub(crate) rollout_summary: String,
    pub(crate) rollout_slug: String,
}

impl StageOneOutput {
    pub(crate) fn parse(source: &str) -> serde_json::Result<Self> {
        let mut output: Self = serde_json::from_str(source)?;
        output.rollout_summary = truncate_text(
            &redact_secrets(output.rollout_summary),
            TruncationPolicy::Bytes(9_000),
        );
        output.rollout_slug = redact_secrets(output.rollout_slug);
        Ok(output)
    }
}

pub(crate) fn output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "rollout_summary": { "type": "string" },
            "rollout_slug": { "type": "string" }
        },
        "required": ["rollout_summary", "rollout_slug"],
        "additionalProperties": false
    })
}
