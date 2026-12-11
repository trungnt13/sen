use crate::JsonSchema;
use crate::TS;
pub use codex_protocol::protocol::OpenaiBillingMode;
use serde::Deserialize;
use serde::Serialize;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct ThreadOpenaiBillingParams {
    pub version: u32,
    pub thread_id: String,
    /// Omit to inspect the loaded thread. With OPENAI_API_KEY, fallback follows ChatGPT credits.
    #[ts(optional = nullable)]
    pub mode: Option<OpenaiBillingMode>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct ThreadOpenaiBillingResponse {
    pub version: u32,
    pub mode: OpenaiBillingMode,
    pub api_available: bool,
    pub using_api: bool,
}
