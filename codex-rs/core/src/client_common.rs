use crate::agent::helper_daybreak::turn::SavedProgramResolution;
pub use codex_api::ResponseEvent;
use codex_model_provider_info::ModelProviderInfo;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ContentItem;
use codex_protocol::models::DEFAULT_IMAGE_DETAIL;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ImageDetail;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use codex_tools::ToolSpec;
use futures::Stream;
use serde_json::Value;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Core inputs to provider request formatting for a single model turn.
/// The rollout trace serializes this shape before transport-specific rewrites.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Prompt {
    /// Conversation context input items.
    #[serde(serialize_with = "codex_rollout_trace::serialize_trace_items")]
    pub input: Vec<Arc<ResponseItem>>,

    /// Tool definitions to inject into this request, empty when supplied by history.
    pub(crate) tools: Arc<[ToolSpec]>,

    /// Whether parallel tool calls are permitted for this prompt.
    pub(crate) parallel_tool_calls: bool,

    pub base_instructions: BaseInstructions,

    /// Optional the output schema for the model's response.
    pub output_schema: Option<Value>,

    /// Whether the Responses API should strictly validate `output_schema`.
    pub output_schema_strict: bool,

    pub(crate) prompt_cache_ttl: Option<crate::PromptCacheTtl>,

    pub(crate) cyber_access_program: Option<codex_protocol::turn_input::CyberAccessProgram>,

    /// Bind each request, including retries and compaction, to the saved choice's owner.
    #[serde(skip)]
    pub(crate) saved_program: Option<Arc<SavedProgramResolution>>,
}

impl Default for Prompt {
    fn default() -> Self {
        Self {
            input: Vec::new(),
            tools: Arc::default(),
            parallel_tool_calls: false,
            base_instructions: BaseInstructions::default(),
            output_schema: None,
            output_schema_strict: true,
            prompt_cache_ttl: None,
            cyber_access_program: None,
            saved_program: None,
        }
    }
}

impl Prompt {
    pub(crate) fn get_formatted_input_for_request(
        &self,
        model_info: &ModelInfo,
    ) -> Vec<Arc<ResponseItem>> {
        let mut input = self.input.clone();
        for item in &mut input {
            if image_details(item)
                .any(|detail| normalized_image_detail(detail, model_info) != detail)
            {
                normalize_image_details(Arc::make_mut(item), model_info);
            }
        }
        input
    }
}

/// Lists image details in the same items and order that `normalize_image_details` edits.
fn image_details(item: &ResponseItem) -> impl Iterator<Item = Option<ImageDetail>> + '_ {
    let (message, output) = match item {
        ResponseItem::Message { content, .. } => (content.as_slice(), &[][..]),
        ResponseItem::FunctionCallOutput { output, .. }
        | ResponseItem::CustomToolCallOutput { output, .. } => {
            (&[][..], output.content_items().unwrap_or_default())
        }
        ResponseItem::AdditionalTools { .. }
        | ResponseItem::Reasoning { .. }
        | ResponseItem::AgentMessage { .. }
        | ResponseItem::LocalShellCall { .. }
        | ResponseItem::FunctionCall { .. }
        | ResponseItem::ToolSearchCall { .. }
        | ResponseItem::CustomToolCall { .. }
        | ResponseItem::ToolSearchOutput { .. }
        | ResponseItem::WebSearchCall { .. }
        | ResponseItem::ImageGenerationCall { .. }
        | ResponseItem::Compaction { .. }
        | ResponseItem::ConfigurationUpdate { .. }
        | ResponseItem::CompactionTrigger { .. }
        | ResponseItem::ContextCompaction { .. }
        | ResponseItem::Other => (&[][..], &[][..]),
    };
    let message = message
        .iter()
        .filter_map(|content_item| match content_item {
            ContentItem::InputImage { detail, .. } => Some(*detail),
            ContentItem::InputText { .. }
            | ContentItem::InputAudio { .. }
            | ContentItem::OutputText { .. } => None,
        });
    let output = output.iter().filter_map(|content_item| match content_item {
        FunctionCallOutputContentItem::InputImage { detail, .. } => Some(*detail),
        FunctionCallOutputContentItem::InputText { .. }
        | FunctionCallOutputContentItem::InputAudio { .. }
        | FunctionCallOutputContentItem::EncryptedContent { .. } => None,
    });
    message.chain(output)
}

/// Apply the same model and provider restrictions to model requests and MCP calls.
pub(crate) fn service_tier_for_request(
    provider: &ModelProviderInfo,
    model: &ModelInfo,
    service_tier: Option<String>,
) -> Option<String> {
    model
        .service_tier_for_request(service_tier)
        .filter(|tier| provider_allows_service_tier(provider, model, tier))
}

pub(crate) fn provider_allows_service_tier(
    provider: &ModelProviderInfo,
    model: &ModelInfo,
    service_tier: &str,
) -> bool {
    // Bedrock requires an advertised tier, even for Flex.
    !provider.is_amazon_bedrock()
        || model
            .service_tiers
            .iter()
            .any(|tier| tier.id == service_tier)
}

fn normalize_image_details(item: &mut ResponseItem, model_info: &ModelInfo) {
    match item {
        ResponseItem::Message { content, .. } => {
            for content_item in Arc::make_mut(content) {
                if let ContentItem::InputImage { detail, .. } = content_item {
                    normalize_image_detail(detail, model_info);
                }
            }
        }
        ResponseItem::FunctionCallOutput { output, .. }
        | ResponseItem::CustomToolCallOutput { output, .. } => {
            if let Some(content) = output.content_items_mut() {
                for content_item in content {
                    if let FunctionCallOutputContentItem::InputImage { detail, .. } = content_item {
                        normalize_image_detail(detail, model_info);
                    }
                }
            }
        }
        ResponseItem::AdditionalTools { .. }
        | ResponseItem::Reasoning { .. }
        | ResponseItem::AgentMessage { .. }
        | ResponseItem::LocalShellCall { .. }
        | ResponseItem::FunctionCall { .. }
        | ResponseItem::ToolSearchCall { .. }
        | ResponseItem::CustomToolCall { .. }
        | ResponseItem::ToolSearchOutput { .. }
        | ResponseItem::WebSearchCall { .. }
        | ResponseItem::ImageGenerationCall { .. }
        | ResponseItem::Compaction { .. }
        | ResponseItem::ConfigurationUpdate { .. }
        | ResponseItem::CompactionTrigger { .. }
        | ResponseItem::ContextCompaction { .. }
        | ResponseItem::Other => {}
    }
}

pub(crate) fn normalize_image_detail(detail: &mut Option<ImageDetail>, model_info: &ModelInfo) {
    *detail = normalized_image_detail(*detail, model_info);
}

fn normalized_image_detail(
    detail: Option<ImageDetail>,
    model_info: &ModelInfo,
) -> Option<ImageDetail> {
    if model_info.use_responses_lite {
        None
    } else if detail == Some(ImageDetail::Original) && !model_info.supports_image_detail_original {
        Some(DEFAULT_IMAGE_DETAIL)
    } else {
        detail
    }
}

/// Whether the producer has posted a response's bill and deferred a turn error.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum ChargePosting {
    #[default]
    Unposted,
    Posted,
    PostedTurnExhausted,
}

/// Core consumes a terminal event and its accounting status together. Other
/// readers of the public response stream see the provider's unmodified event.
#[derive(Debug)]
pub(crate) struct SamplingEvent {
    pub(crate) event: Result<ResponseEvent>,
    pub(crate) posting: ChargePosting,
}

pub(crate) enum SamplingOutput {
    Status,
    Provisional,
    Accepted,
}

/// A retryable request holds the response identity and empty item headers until
/// the model yields content, finalizes an item, or successfully completes.
pub(crate) fn sampling_output(event: &ResponseEvent) -> SamplingOutput {
    let accepted = match event {
        ResponseEvent::ServerModel(_)
        | ResponseEvent::ModelVerifications(_)
        | ResponseEvent::SafetyBuffering(_)
        | ResponseEvent::ServerReasoningIncluded(_)
        | ResponseEvent::RateLimits(_)
        | ResponseEvent::ModelsEtag(_)
        | ResponseEvent::ModelEtag(_) => return SamplingOutput::Status,
        ResponseEvent::Created { .. }
        | ResponseEvent::TurnModerationMetadata(_)
        | ResponseEvent::GuardianAssessment(_)
        | ResponseEvent::ReasoningSummaryPartAdded { .. } => false,
        ResponseEvent::Completed { .. } | ResponseEvent::OutputItemDone(_) => true,
        ResponseEvent::OutputItemAdded(item) => match item {
            ResponseItem::FunctionCall { arguments, .. } => !arguments.is_empty(),
            ResponseItem::CustomToolCall { input, .. } => !input.is_empty(),
            _ => crate::turn_timing::response_item_records_turn_ttft(item),
        },
        ResponseEvent::OutputTextDelta(delta)
        | ResponseEvent::ToolCallInputDelta { delta, .. }
        | ResponseEvent::ReasoningSummaryDelta { delta, .. }
        | ResponseEvent::ReasoningContentDelta { delta, .. }
        | ResponseEvent::ReasoningSummaryDone { text: delta, .. } => !delta.is_empty(),
    };
    if accepted {
        SamplingOutput::Accepted
    } else {
        SamplingOutput::Provisional
    }
}

/// Provider usage with the producer's accounting status.
#[derive(Debug)]
pub(crate) struct SamplingUsage {
    pub(crate) provider: Option<codex_protocol::protocol::TokenUsage>,
    pub(crate) posting: ChargePosting,
}

#[cfg(test)]
impl From<codex_protocol::protocol::TokenUsage> for SamplingUsage {
    fn from(provider: codex_protocol::protocol::TokenUsage) -> Self {
        Self {
            provider: Some(provider),
            posting: ChargePosting::Unposted,
        }
    }
}

impl From<Result<ResponseEvent>> for SamplingEvent {
    fn from(event: Result<ResponseEvent>) -> Self {
        Self {
            event,
            posting: ChargePosting::Unposted,
        }
    }
}

pub(crate) struct SamplingStream {
    pub(crate) upstream_request_id: Option<String>,
    pub(crate) routing_affinity: Option<codex_http_client::ChatGptRoutingAffinity>,
    pub(crate) rx_event: mpsc::Receiver<SamplingEvent>,
    pub(crate) interrupt: Option<oneshot::Sender<codex_api::ResponseInterrupt>>,
    /// Signals the mapper task that the consumer stopped polling before the
    /// provider stream reached its own terminal event.
    pub(crate) consumer_dropped: CancellationToken,
    /// Once settlement begins, a steer waits for its terminal accounting decision.
    pub(crate) settlement_started: Arc<std::sync::atomic::AtomicBool>,
}

impl SamplingStream {
    /// A cancelled turn discards any queued event, including an incomplete response's usage.
    pub(crate) fn accept_for_turn(
        event: Option<SamplingEvent>,
        cancellation: &CancellationToken,
    ) -> Option<SamplingEvent> {
        if cancellation.is_cancelled() {
            Some(Err(CodexErr::TurnAborted).into())
        } else {
            event
        }
    }

    pub(crate) async fn next_for_turn(
        &mut self,
        cancellation: &CancellationToken,
    ) -> Option<SamplingEvent> {
        let event = tokio::select! {
            biased;
            event = self.rx_event.recv() => event,
            () = cancellation.cancelled() => return Some(Err(CodexErr::TurnAborted).into()),
        };
        Self::accept_for_turn(event, cancellation)
    }
}

impl Stream for SamplingStream {
    type Item = SamplingEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx_event.poll_recv(cx)
    }
}

impl Drop for SamplingStream {
    fn drop(&mut self) {
        self.consumer_dropped.cancel();
    }
}

/// Provider response events without turn-level accounting.
pub struct ResponseStream(pub(crate) SamplingStream);

impl Stream for ResponseStream {
    type Item = Result<ResponseEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.0)
            .poll_next(cx)
            .map(|event| event.map(|event| event.event))
    }
}

#[cfg(test)]
#[path = "client_common_tests.rs"]
mod tests;
