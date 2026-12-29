use axum::Json;
use axum::body::Body;
use axum::body::Bytes;
use axum::body::to_bytes;
use axum::http::StatusCode;
use axum::http::header::CONTENT_LENGTH;
use axum::response::IntoResponse;
use axum::response::Response;
use serde_json::Value;
use serde_json::json;

use super::BridgeState;
use super::MAX_IMAGE_RESULT_BYTES;
use super::dispatch_tool;
use super::tool_inventory;

pub(super) const BRIDGE_TOOLS: [&str; 3] = [
    codex_code_mode::PUBLIC_TOOL_NAME,
    codex_code_mode::WAIT_TOOL_NAME,
    "direct_tool",
];

#[tracing::instrument(level = "trace", skip_all)]
pub(super) async fn serve_request(state: &BridgeState, bytes: &[u8]) -> Response {
    let request: Value = match serde_json::from_slice::<Value>(bytes) {
        Ok(request) if request["jsonrpc"] == "2.0" && request["method"].is_string() => request,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let Some(id) = request.get("id") else {
        return StatusCode::ACCEPTED.into_response();
    };
    if !(id.as_str().is_some_and(|id| id.len() <= 1024) || id.is_i64() || id.is_u64()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let result = match request["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
            "serverInfo":{"name":"tools","version":env!("CARGO_PKG_VERSION")},
        }),
        "tools/list" => tool_inventory(state).await,
        "tools/call" => {
            let params = &request["params"];
            if !BRIDGE_TOOLS.contains(&params["name"].as_str().unwrap_or_default()) {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let (mut parts, body) = dispatch_tool(state, params.clone()).await.into_parts();
            if parts.status.is_success()
                && let Ok(body) = to_bytes(body, MAX_IMAGE_RESULT_BYTES).await
            {
                // Reuse the canonical JSON body without copying large image results.
                let prefix = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":"#);
                let length = prefix.len() + body.len() + 1;
                parts.headers.insert(CONTENT_LENGTH, length.into());
                let chunks = [Bytes::from(prefix), body, Bytes::from_static(b"}")];
                let stream = futures::stream::iter(chunks.map(Ok::<_, std::convert::Infallible>));
                return Response::from_parts(parts, Body::from_stream(stream));
            }
            json!({"isError":true,"content":[{"type":"text","text":"SEN tool is not available"}]})
        }
        _ => return Json(
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}),
        )
        .into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}
