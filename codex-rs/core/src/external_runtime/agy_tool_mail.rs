use std::sync::Mutex;

use anyhow::Context;
use axum::response::Response;
use codex_protocol::ResponseItemId;
use serde_json::Value;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::bounded_tool_response;
use crate::external_runtime::agy_mail;
use crate::external_runtime::input_messages;
use crate::session::session::Session;

/// Tracks offers within one print invocation, not durable delivery receipts.
#[derive(Default)]
pub(in crate::external_runtime) struct AgyMailbox {
    prompt_ids: Vec<ResponseItemId>,
    offered: Mutex<Vec<ResponseItemId>>,
}

impl AgyMailbox {
    pub(in crate::external_runtime) fn new(prompt_ids: Vec<ResponseItemId>) -> Self {
        Self {
            prompt_ids,
            ..Self::default()
        }
    }

    pub(in crate::external_runtime) fn offered(&self) -> Vec<ResponseItemId> {
        self.offered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[tracing::instrument(skip_all, err)]
    pub(super) async fn append(
        &self,
        session: &Session,
        cancel: &CancellationToken,
        body: &mut Value,
    ) -> anyhow::Result<Option<Response>> {
        let pending = agy_mail::pending(session).await?;
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let already_offered = self.offered();
        let content = body["content"]
            .as_array_mut()
            .context("Missing ASM tool result content")?;
        let mut ids = Vec::new();
        for mail in pending {
            let id = mail.id.as_ref().context("AGY pending mail has no ID")?;
            if self.prompt_ids.contains(id) || already_offered.contains(id) {
                continue;
            }
            for text in input_messages([&mail.to_model_input_item()])? {
                content.push(json!({"type":"text","text":text}));
            }
            ids.push(id.clone());
        }
        if ids.is_empty() {
            return Ok(None);
        }
        let response = bounded_tool_response(body)?;
        agy_mail::reserve(session, &ids).await?;
        self.offered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(ids);
        Ok(Some(response))
    }
}
