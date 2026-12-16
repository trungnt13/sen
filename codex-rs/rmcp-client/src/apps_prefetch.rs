//! One stateless, read-only Apps startup exchange. Only the small handshake
//! replies are read eagerly. RMCP still authenticates, negotiates and decodes
//! the original responses. Any request mismatch discards the unused suffix.
use rmcp::model::InitializeResult;
use rmcp::model::ListToolsResult;
use serde::de::IgnoredAny;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;

use codex_api::SharedAuthProvider;
use codex_exec_server::ExecServerError;
use codex_exec_server::HttpClient;
use codex_exec_server::HttpHeader;
use codex_exec_server::HttpRedirectPolicy;
use codex_exec_server::HttpRequestParams;
use codex_exec_server::HttpRequestResponse;
use codex_exec_server::HttpResponseBodyStream;
use http::HeaderValue;
use rmcp::model::InitializeRequestParams;
use rmcp::model::JsonRpcMessage;
use rmcp::model::ServerJsonRpcMessage;
use rmcp::model::ServerResult;
use rmcp::transport::streamable_http_client::StreamableHttpPostResponse;
use serde_json::Value;
use serde_json::json;
use tokio_util::task::AbortOnDropHandle;

use crate::bounded_stdio_transport::MAX_MCP_STDIO_LINE_BYTES;
use crate::http_client_adapter::collect_body;
use crate::http_client_adapter::protocol_headers;
use crate::utils::build_default_headers;

const APPS_URL: &str = "https://chatgpt.com/backend-api/ps/mcp";
const VERSION: &str = "2025-06-18";
type Response = (HttpRequestResponse, HttpResponseBodyStream);

// Decode the expected result directly, preserving RMCP's envelope checks
// without buffering every tool a second time for the untagged result enum.
type ExpectedReply<T> = JsonRpcMessage<IgnoredAny, T, IgnoredAny>;

enum Reply {
    Initialize(Box<ServerJsonRpcMessage>),
    Accepted,
    Listing(AbortOnDropHandle<Result<Response, ExecServerError>>),
}

/// Single-use replies for the initial transport, never for session recovery.
pub struct AppsPrefetch {
    first_listing: Arc<OnceLock<PathBuf>>,
    deadline: tokio::time::Instant,
    pending: Mutex<VecDeque<(HttpRequestParams, Reply)>>,
}

fn matches_request(actual: &HttpRequestParams, expected: &HttpRequestParams) -> bool {
    if actual.method != expected.method || actual.url != expected.url || !actual.stream_response {
        return false;
    }
    // Trace identifiers belong to the issuing task. All other fields, including
    // credentials, attribution, request IDs, capabilities and tool filters, must match.
    let Ok(mut body) = serde_json::from_slice::<Value>(
        actual.body.as_ref().map(AsRef::as_ref).unwrap_or_default(),
    ) else {
        return false;
    };
    if let Some(meta) = body
        .pointer_mut("/params/_meta")
        .and_then(Value::as_object_mut)
    {
        meta.remove("traceparent");
        meta.remove("tracestate");
    }
    let Some(bytes) = expected.body.as_ref() else {
        return false;
    };
    let headers = actual
        .headers
        .iter()
        .filter(|h| !matches!(h.name.as_str(), "traceparent" | "tracestate"))
        .collect::<Vec<_>>();
    headers.len() == expected.headers.len()
        && expected.headers.iter().all(|h| headers.contains(&h))
        && serde_json::from_slice::<Value>(bytes.as_ref()).is_ok_and(|v| v == body)
}

fn stateless_json(response: &HttpRequestResponse) -> bool {
    response.status == 200
        && response
            .headers
            .iter()
            .all(|h| !h.name.eq_ignore_ascii_case("mcp-session-id"))
        && response.headers.iter().any(|h| {
            h.name.eq_ignore_ascii_case("content-type") && h.value.starts_with("application/json")
        })
}

impl AppsPrefetch {
    /// Called only after RMCP applies the actual request's authentication and edits.
    pub(super) async fn take(
        &self,
        params: &HttpRequestParams,
    ) -> Option<StreamableHttpPostResponse> {
        let reply = {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (expected, reply) = pending.pop_front()?;
            if tokio::time::Instant::now() >= self.deadline || !matches_request(params, &expected) {
                pending.clear();
                return None;
            }
            reply
        };
        match reply {
            Reply::Initialize(message) => Some(StreamableHttpPostResponse::Json(*message, None)),
            Reply::Accepted => Some(StreamableHttpPostResponse::Accepted),
            Reply::Listing(task) => {
                let cache = self.first_listing.get()?;
                // Decode exactly once with the normal SDK type. A speculative
                // failure must not consume the foreground request.
                let bytes = tokio::time::timeout_at(self.deadline, async {
                    let (response, mut stream) = task.await.ok()?.ok()?;
                    if !stateless_json(&response) {
                        return None;
                    }
                    collect_body(&mut stream, Some(MAX_MCP_STDIO_LINE_BYTES))
                        .await
                        .ok()
                })
                .await
                .ok()??;
                let JsonRpcMessage::Response(reply) =
                    serde_json::from_slice::<ExpectedReply<ListToolsResult>>(&bytes).ok()?
                else {
                    return None;
                };
                if reply.id != rmcp::model::RequestId::Number(1)
                    || reply.result.tools.is_empty()
                    // A different process may have refreshed while the request was in flight.
                    || !matches!(tokio::fs::try_exists(cache).await, Ok(false))
                    || tokio::time::Instant::now() >= self.deadline
                {
                    return None;
                }
                tracing::debug!("using prepared Apps listing");
                let message = ServerJsonRpcMessage::response(
                    ServerResult::ListToolsResult(reply.result),
                    reply.id,
                );
                Some(StreamableHttpPostResponse::Json(message, None))
            }
        }
    }
}

/// Begin only the legacy exchange with the built-in Apps service. Never
/// follow redirects, forward a session ID, retry, or refresh credentials.
#[tracing::instrument(level = "debug", skip_all)]
pub async fn preload_stateless_apps(
    http: Arc<dyn HttpClient>,
    custom: Option<HashMap<String, String>>,
    auth: SharedAuthProvider,
    params: InitializeRequestParams,
    first_listing: Arc<OnceLock<PathBuf>>,
    deadline: tokio::time::Instant,
) -> Option<Arc<AppsPrefetch>> {
    let mut headers = build_default_headers(custom, /*env_http_headers*/ None).ok()?;
    headers.extend(auth.to_auth_headers().ok()?);
    headers.insert(
        http::header::ACCEPT,
        HeaderValue::from_static("text/event-stream, application/json"),
    );
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let mut request = HttpRequestParams {
        method: "POST".into(),
        url: APPS_URL.into(),
        headers: protocol_headers(&headers),
        body: None,
        timeout_ms: Some(5_000),
        redirect_policy: HttpRedirectPolicy::Stop,
        request_id: "buffered-request".into(),
        stream_response: true,
    };
    let mut pending = VecDeque::new();
    let init = json!({"jsonrpc":"2.0","method":"initialize","id":0,"params":params});
    request.body = Some(serde_json::to_vec(&init).ok()?.into());
    let (response, mut stream) = http.http_request_stream(request.clone()).await.ok()?;
    if !stateless_json(&response) {
        return None;
    }
    let bytes = collect_body(&mut stream, Some(64 * 1024)).await.ok()?;
    let JsonRpcMessage::Response(reply) =
        serde_json::from_slice::<ExpectedReply<InitializeResult>>(&bytes).ok()?
    else {
        return None;
    };
    if reply.id != rmcp::model::RequestId::Number(0)
        || reply.result.protocol_version.as_str() != VERSION
        || reply.result.capabilities.tools.is_none()
    {
        return None;
    }
    let message =
        ServerJsonRpcMessage::response(ServerResult::InitializeResult(reply.result), reply.id);
    pending.push_back((request.clone(), Reply::Initialize(Box::new(message))));
    request.headers.push(HttpHeader {
        name: "mcp-protocol-version".into(),
        value: VERSION.into(),
        value_env_var: None,
    });
    let notification = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    request.body = Some(serde_json::to_vec(&notification).ok()?.into());
    let ack = http.http_request_stream(request.clone()).await.ok()?;
    if !matches!(ack.0.status, 202 | 204)
        || ack
            .0
            .headers
            .iter()
            .any(|h| h.name.eq_ignore_ascii_case("mcp-session-id"))
    {
        return None;
    }
    pending.push_back((request.clone(), Reply::Accepted));

    // RMCP starts its two counters at zero. If its wire format changes, the
    // exact match above falls back to the SDK's own request.
    let list = json!({"jsonrpc":"2.0","method":"tools/list","id":1,"params":{"_meta":{"progressToken":0}}});
    request.body = Some(serde_json::to_vec(&list).ok()?.into());
    let transport = Arc::clone(&http);
    let send = request.clone();
    let task = tokio::spawn(async move { transport.http_request_stream(send).await });
    pending.push_back((request, Reply::Listing(AbortOnDropHandle::new(task))));
    Some(Arc::new(AppsPrefetch {
        deadline,
        first_listing,
        pending: Mutex::new(pending),
    }))
}
