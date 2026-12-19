use axum::Json;
use axum::body::Body;
use axum::body::Bytes;
use axum::body::HttpBody;
use axum::body::to_bytes;
use axum::http::StatusCode;
use axum::http::header::CONTENT_LENGTH;
use axum::response::IntoResponse;
use axum::response::Response;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;

use super::BridgeState;
use super::MAX_IMAGE_RESULT_BYTES;
use super::bounded_tool_response;
use super::dispatch_tool;
use super::tool_inventory;
use super::tool_response_limit;
use crate::external_runtime::NativeMailbox;
use crate::external_runtime::cursor_mail::Delivery;
use crate::external_runtime::cursor_mail::NO_NATIVE_MAIL;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use anyhow::Context;
use tokio_util::sync::CancellationToken;

pub(super) const CODE_MODE_TOOLS: [&str; 2] = [
    codex_code_mode::PUBLIC_TOOL_NAME,
    codex_code_mode::WAIT_TOOL_NAME,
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
            "serverInfo":{"name":"asm","version":env!("CARGO_PKG_VERSION")},
        }),
        "tools/list" => tool_inventory(state).await,
        "tools/call" => {
            let params = &request["params"];
            if !CODE_MODE_TOOLS.contains(&params["name"].as_str().unwrap_or_default()) {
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
            json!({"isError":true,"content":[{"type":"text","text":"ASM tool is not available"}]})
        }
        _ => return Json(
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}),
        )
        .into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

#[tracing::instrument(level = "trace", skip_all)]
pub(super) async fn append_mailbox_response(
    session: &Arc<Session>,
    turn: &Arc<TurnContext>,
    mailbox: &NativeMailbox,
    mut body: Value,
    mut response: Response,
    disconnected: &CancellationToken,
) -> anyhow::Result<Response> {
    let initial_content = body["content"]
        .as_array()
        .context("Missing ASM tool result content")?
        .len();
    let woke_for_mail = mailbox.take_wake();
    if woke_for_mail {
        mailbox
            .append(session, turn, Delivery::Mail(&mut body))
            .await?;
        response = bounded_tool_response(&body)?;
    }
    let limit = tool_response_limit(&body);
    let remaining = limit.saturating_sub(response.body().size_hint().upper().unwrap_or(limit));
    let content = body["content"]
        .as_array_mut()
        .context("Missing ASM tool result content")?;
    let before_steer = content.len();
    if let Err(error) = mailbox
        .append(
            session,
            turn,
            Delivery::AgySteers {
                content,
                remaining,
                cancellation: disconnected,
            },
        )
        .await
    {
        // The native turn reports the failed commit. Do not mask a completed tool call.
        tracing::warn!(%error, "Antigravity steering callback failed");
        return Ok(response);
    }
    if woke_for_mail && content.len() == initial_content {
        let reminder = json!({"type":"text","text":NO_NATIVE_MAIL});
        if (reminder.to_string().len() as u64) < remaining {
            content.push(reminder);
        }
    }
    if content.len() != before_steer {
        bounded_tool_response(&body)
    } else {
        Ok(response)
    }
}
