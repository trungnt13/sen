use crate::auth::SharedAuthProvider;
use crate::common::ResponseStream;
use crate::common::ResponsesApiRequest;
use crate::common::with_tool_results;
use crate::endpoint::session::EndpointSession;
use crate::error::ApiError;
use crate::provider::Provider;
use crate::request_audit::RequestAuditTransport;
use crate::request_audit::record_responses_request;
use crate::requests::Compression;
use crate::requests::chat::build_chat_request;
use crate::requests::gemini::build_gemini_request;
use crate::requests::headers::build_session_headers;
use crate::requests::headers::insert_header;
use crate::requests::headers::subagent_header;
use crate::sse::chat::spawn_chat_stream;
use crate::sse::gemini::spawn_gemini_stream;
use crate::sse::spawn_response_stream;
use crate::telemetry::SseTelemetry;
use codex_client::EncodedJsonBody;
use codex_client::HttpTransport;
use codex_client::RequestCompression;
use codex_client::RequestTelemetry;
use codex_client::TransportError;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::models::ToolResultBody;
use codex_protocol::protocol::SessionSource;
use http::HeaderMap;
use http::HeaderValue;
use http::Method;
use http::StatusCode;
use serde_json::Value;
use std::sync::Arc;
use std::sync::OnceLock;
use tracing::instrument;

#[derive(Clone, Copy)]
enum FunctionApi {
    Chat,
    Gemini,
}

pub struct ResponsesClient<T: HttpTransport> {
    session: EndpointSession<T>,
    sse_telemetry: Option<Arc<dyn SseTelemetry>>,
}

#[derive(Default)]
pub struct ResponsesOptions {
    pub session_id: Option<String>,
    pub thread_id: Option<String>,
    pub session_source: Option<SessionSource>,
    pub extra_headers: HeaderMap,
    pub compression: Compression,
    pub tool_results: Vec<(usize, usize, Arc<ToolResultBody>)>,
    pub turn_state: Option<Arc<OnceLock<String>>>,
}

impl<T: HttpTransport> ResponsesClient<T> {
    pub fn new(transport: T, provider: Provider, auth: SharedAuthProvider) -> Self {
        Self {
            session: EndpointSession::new(transport, provider, auth),
            sse_telemetry: None,
        }
    }

    pub fn with_telemetry(
        self,
        request: Option<Arc<dyn RequestTelemetry>>,
        sse: Option<Arc<dyn SseTelemetry>>,
    ) -> Self {
        Self {
            session: self.session.with_request_telemetry(request),
            sse_telemetry: sse,
        }
    }

    #[instrument(skip_all)]
    pub async fn stream_chat_request(
        &self,
        request: &ResponsesApiRequest,
        extra_headers: HeaderMap,
        on_encoded: impl FnOnce(&bytes::Bytes),
    ) -> Result<ResponseStream, ApiError> {
        self.stream_function_request(FunctionApi::Chat, request, extra_headers, on_encoded)
            .await
    }

    #[instrument(skip_all)]
    pub async fn stream_gemini_request(
        &self,
        request: &ResponsesApiRequest,
        extra_headers: HeaderMap,
        on_encoded: impl FnOnce(&bytes::Bytes),
    ) -> Result<ResponseStream, ApiError> {
        self.stream_function_request(FunctionApi::Gemini, request, extra_headers, on_encoded)
            .await
    }

    async fn stream_function_request(
        &self,
        api: FunctionApi,
        request: &ResponsesApiRequest,
        mut extra_headers: HeaderMap,
        on_encoded: impl FnOnce(&bytes::Bytes),
    ) -> Result<ResponseStream, ApiError> {
        let ((projected_request, tool_names), path) = match api {
            FunctionApi::Chat => (build_chat_request(request)?, crate::CHAT_COMPLETIONS_PATH),
            FunctionApi::Gemini => {
                extra_headers.insert("api-revision", HeaderValue::from_static("2026-05-20"));
                (
                    build_gemini_request(request)?,
                    crate::GEMINI_INTERACTIONS_PATH,
                )
            }
        };
        let projected_service_tier = projected_request
            .get("service_tier")
            .and_then(Value::as_str)
            .and_then(ServiceTier::from_request_value);
        let body = EncodedJsonBody::encode(&projected_request)
            .map_err(|err| ApiError::Stream(format!("failed to encode function request: {err}")))?;
        drop(projected_request);
        on_encoded(body.shared_bytes());
        let (stream, request_started_at) = self
            .session
            .stream_encoded_json_with(Method::POST, path, extra_headers, Some(body), |req| {
                req.headers.insert(
                    http::header::ACCEPT,
                    HeaderValue::from_static("text/event-stream"),
                );
            })
            .await?;

        let spawn_stream = match api {
            FunctionApi::Chat => spawn_chat_stream,
            FunctionApi::Gemini => {
                tracing::debug!(
                    requested_service_tier =
                        projected_service_tier.map_or("standard", ServiceTier::request_value),
                    "Gemini Interactions service tier"
                );
                spawn_gemini_stream
            }
        };
        Ok(spawn_stream(
            stream,
            self.session.provider().stream_idle_timeout,
            tool_names,
            self.sse_telemetry.clone(),
            request_started_at,
        ))
    }

    pub async fn stream_request(
        &self,
        request: ResponsesApiRequest,
        options: ResponsesOptions,
    ) -> Result<ResponseStream, ApiError> {
        self.stream_request_with_observer(request, options, |_| {})
            .await
    }

    /// Observes the encoded request before private connector results are attached.
    #[instrument(
        name = "responses.stream_request",
        level = "info",
        skip_all,
        fields(
            transport = "responses_http",
            http.method = "POST",
            api.path = "/responses"
        )
    )]
    pub async fn stream_request_with_observer(
        &self,
        request: ResponsesApiRequest,
        options: ResponsesOptions,
        on_encoded: impl FnOnce(&bytes::Bytes),
    ) -> Result<ResponseStream, ApiError> {
        let ResponsesOptions {
            session_id,
            thread_id,
            session_source,
            extra_headers,
            compression,
            tool_results,
            turn_state,
        } = options;
        let body = EncodedJsonBody::encode(&request)
            .map_err(|e| ApiError::Stream(format!("failed to encode responses request: {e}")))?;

        record_responses_request(RequestAuditTransport::Http, body.as_bytes())?;
        on_encoded(body.shared_bytes());
        let mut headers = extra_headers;
        if let Some(ref thread_id) = thread_id {
            insert_header(&mut headers, "x-client-request-id", thread_id);
        }
        headers.extend(build_session_headers(session_id, thread_id));
        if let Some(subagent) = subagent_header(&session_source) {
            insert_header(&mut headers, "x-openai-subagent", &subagent);
        }

        if !tool_results.is_empty()
            && let Ok(json) = std::str::from_utf8(body.as_bytes())
            && let Some(json) = with_tool_results(json, &tool_results)
        {
            let stream = self
                .stream_encoded(
                    body.with_private_json(json),
                    headers.clone(),
                    compression,
                    turn_state.clone(),
                )
                .await;
            // A redirect that preserves the request body must start over without private results.
            if !matches!(
                stream,
                Err(ApiError::Transport(TransportError::Http {
                    status: StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT,
                    headers: Some(ref headers),
                    ..
                })) if headers.get(http::header::LOCATION).is_some_and(|location| !location.is_empty())
            ) {
                return stream;
            }
        }
        self.stream_encoded(body, headers, compression, turn_state)
            .await
    }

    #[instrument(
        name = "responses.stream",
        level = "info",
        skip_all,
        fields(
            transport = "responses_http",
            http.method = "POST",
            api.path = "/responses",
            turn.has_state = turn_state.is_some()
        )
    )]
    pub async fn stream(
        &self,
        body: Value,
        extra_headers: HeaderMap,
        compression: Compression,
        turn_state: Option<Arc<OnceLock<String>>>,
    ) -> Result<ResponseStream, ApiError> {
        let body = EncodedJsonBody::encode(&body)
            .map_err(|e| ApiError::Stream(format!("failed to encode responses request: {e}")))?;
        record_responses_request(RequestAuditTransport::Http, body.as_bytes())?;
        self.stream_encoded(body, extra_headers, compression, turn_state)
            .await
    }

    async fn stream_encoded(
        &self,
        body: EncodedJsonBody,
        extra_headers: HeaderMap,
        compression: Compression,
        turn_state: Option<Arc<OnceLock<String>>>,
    ) -> Result<ResponseStream, ApiError> {
        let request_compression = match compression {
            Compression::None => RequestCompression::None,
            Compression::Zstd => RequestCompression::Zstd,
        };

        let (stream_response, request_started_at) = self
            .session
            .stream_encoded_json_with(
                Method::POST,
                "/responses",
                extra_headers,
                Some(body),
                |req| {
                    req.headers.insert(
                        http::header::ACCEPT,
                        HeaderValue::from_static("text/event-stream"),
                    );
                    req.compression = request_compression;
                },
            )
            .await?;

        Ok(spawn_response_stream(
            stream_response,
            self.session.provider().stream_idle_timeout,
            self.sse_telemetry.clone(),
            turn_state,
            Some(request_started_at),
        ))
    }
}
