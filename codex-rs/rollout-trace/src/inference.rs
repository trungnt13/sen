use std::fmt::Display;
use std::sync::Arc;

use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::TokenUsage;
use http::HeaderMap;
use serde::Serialize;
use serde::Serializer;
use serde::ser::Error;
use serde::ser::SerializeSeq;

use crate::AgentThreadId;
use crate::CodexTurnId;
use crate::TraceWriter;

/// Turn-local inference trace handle that records nothing in SEN.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct InferenceTraceContext;

/// Upstream inference attempt handle that records nothing in SEN.
#[derive(Debug)]
#[non_exhaustive]
pub struct InferenceTraceAttempt;

impl InferenceTraceContext {
    pub fn disabled() -> Self {
        Self
    }

    pub fn enabled(
        _writer: Arc<TraceWriter>,
        _thread_id: AgentThreadId,
        _codex_turn_id: CodexTurnId,
        _model: String,
        _provider_name: String,
    ) -> Self {
        Self
    }

    pub fn stripped_output_ids<'a>(
        &self,
        _input: impl IntoIterator<Item = &'a ResponseItem>,
    ) -> Vec<(usize, String)> {
        Vec::new()
    }

    pub fn start_attempt(&self) -> InferenceTraceAttempt {
        InferenceTraceAttempt
    }
}

impl InferenceTraceAttempt {
    pub fn disabled() -> Self {
        Self
    }

    pub fn is_enabled(&self) -> bool {
        false
    }

    pub fn needs_output_items(&self) -> bool {
        false
    }

    pub fn add_request_headers(&self, _headers: &mut HeaderMap) {}

    pub fn record_started<P: Serialize + Send + Sync + 'static>(
        &self,
        _outgoing: impl AsRef<[u8]> + Send + 'static,
        _prepared_prompt: Arc<P>,
        _stripped_tool_output_ids: Vec<(usize, String)>,
        _warmup_context: impl FnOnce() -> serde_json::Result<Option<Vec<u8>>> + Send + 'static,
    ) {
    }

    pub fn record_completed(
        &self,
        _response_id: &str,
        _upstream_request_id: Option<&str>,
        _token_usage: &Option<TokenUsage>,
        _output_items: &[ResponseItem],
    ) {
    }

    pub fn record_failed(
        &self,
        _error: impl Display,
        _upstream_request_id: Option<&str>,
        _output_items: &[ResponseItem],
    ) {
    }

    pub fn record_cancelled(
        &self,
        _reason: impl Display,
        _upstream_request_id: Option<&str>,
        _output_items: &[ResponseItem],
    ) {
    }
}

/// Serializes Core history or received response items for replay, preserving
/// readable reasoning that the outbound request serializer can omit.
pub fn serialize_trace_items<S: Serializer>(
    items: &[impl std::borrow::Borrow<ResponseItem>],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut sequence = serializer.serialize_seq(Some(items.len()))?;
    for item in items {
        let item = item.borrow();
        if let ResponseItem::Reasoning {
            content: Some(content),
            ..
        } = item
        {
            let mut value = serde_json::to_value(item).map_err(S::Error::custom)?;
            value["content"] = serde_json::to_value(content).map_err(S::Error::custom)?;
            sequence.serialize_element(&value)?;
        } else {
            sequence.serialize_element(item)?;
        }
    }
    sequence.end()
}

#[cfg(test)]
mod tests {
    use codex_protocol::ResponseItemId;
    use codex_protocol::models::ReasoningItemContent;
    use codex_protocol::models::ReasoningItemReasoningSummary;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn disabled_attempt_adds_no_request_headers() {
        let mut headers = HeaderMap::new();

        InferenceTraceAttempt::disabled().add_request_headers(&mut headers);

        assert!(headers.is_empty());
    }

    #[test]
    fn traced_response_item_preserves_reasoning_content_omitted_by_normal_serializer() {
        let item = ResponseItem::Reasoning {
            id: Some(ResponseItemId::with_suffix("rs", "1")),
            summary: vec![ReasoningItemReasoningSummary::SummaryText {
                text: "summary".to_string(),
            }],
            content: Some(vec![ReasoningItemContent::Text {
                text: "raw reasoning".to_string(),
            }]),
            encrypted_content: Some("encoded".to_string()),
            internal_chat_message_metadata_passthrough: None,
        };

        let normal = serde_json::to_value(&item).expect("response item serializes");
        let traced =
            serialize_trace_items(std::slice::from_ref(&item), serde_json::value::Serializer)
                .expect("trace item serializes");

        assert_eq!(normal.get("content"), None);
        assert_eq!(
            traced,
            json!([{
                "type": "reasoning",
                "id": "rs_1",
                "summary": [{"type": "summary_text", "text": "summary"}],
                "content": [{"type": "text", "text": "raw reasoning"}],
                "encrypted_content": "encoded",
            }]),
        );
    }
}
