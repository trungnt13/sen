//! Keep the Responses WebSocket cache and fallback generation in sync across turns and prewarm.

use super::ModelClient;
use super::ModelClientSession;
use super::WebsocketSession;
use codex_extension_api::ExtensionDataInit;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::WireApi;
use codex_otel::SessionTelemetry;
use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrKind;
use std::sync::MutexGuard;
use std::time::Duration;
use tokio::time::Instant;
use tracing::warn;

const WEBSOCKET_FALLBACK_COOLDOWN: Duration = Duration::from_mins(5);

#[derive(Debug, Default)]
pub(super) struct WebsocketState {
    pub(super) cached: WebsocketSession,
    pub(super) fallback: Option<HttpFallback>,
    pub(super) generation: u64,
}

impl WebsocketState {
    pub(super) fn is_current(&self, generation: u64) -> bool {
        self.fallback.is_none() && self.generation == generation
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum HttpFallback {
    Until(Instant),
    Session,
}

impl ModelClient {
    pub(super) fn websocket_state(&self) -> MutexGuard<'_, WebsocketState> {
        self.state
            .websocket
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn active_websocket_generation(&self) -> Option<u64> {
        if self.state.provider.info().wire_api != WireApi::Responses
            || !self.state.provider.info().supports_websockets
        {
            return None;
        }
        let state = self.websocket_state();
        state.fallback.is_none().then_some(state.generation)
    }

    /// Inherit the deadline, not the parent's socket or continuation.
    pub(crate) fn inherit_websocket_settings(
        &self,
        provider: &mut ModelProviderInfo,
        init: &mut ExtensionDataInit,
    ) {
        provider.supports_websockets &= self.state.provider.info().wire_api == WireApi::Responses
            && self.state.provider.info().supports_websockets;
        if let Some(fallback) = self.websocket_state().fallback {
            init.insert(fallback);
        }
    }

    /// Reconsider the transport at a request boundary, never between its retries.
    pub(crate) fn retry_websocket_at_request_start(&self) {
        let mut state = self.websocket_state();
        if let Some(HttpFallback::Until(deadline)) = state.fallback
            && Instant::now() >= deadline
        {
            // A prewarm socket may still be checked out while HTTP is active.
            state.generation += 1;
            state.fallback = None;
        }
    }
}

impl Drop for ModelClientSession {
    fn drop(&mut self) {
        let mut state = self.client.websocket_state();
        if state.is_current(self.websocket_generation) {
            state.cached = std::mem::take(&mut self.websocket_session);
        }
    }
}

impl ModelClientSession {
    pub(crate) fn is_websocket_generation_active(&self) -> bool {
        self.client.active_websocket_generation() == Some(self.websocket_generation)
    }

    pub(crate) fn retry_websocket_at_request_start(&self) {
        // Billing policy may have selected a different client for this request.
        self.client.retry_websocket_at_request_start();
    }

    pub(super) fn force_http_fallback(
        &self,
        fallback: HttpFallback,
        session_telemetry: &SessionTelemetry,
        err: &CodexErr,
    ) -> bool {
        if self.client.state.provider.info().wire_api != WireApi::Responses
            || !self.client.state.provider.info().supports_websockets
        {
            return false;
        }
        let activated = {
            let mut state = self.client.websocket_state();
            // An in-flight upgrade rejection wins even if a different attempt fell back first.
            if matches!(fallback, HttpFallback::Until(_))
                && !state.is_current(self.websocket_generation)
            {
                return false;
            }
            state.cached = WebsocketSession::default();
            state.fallback.replace(fallback).is_none()
        };
        if activated {
            let reason: &'static str = CodexErrKind::from(err).into();
            let http_status_code = err.http_status_code_value();
            warn!(reason, http_status_code, "falling back to HTTP");
            let status = http_status_code.map(|code| code.to_string());
            session_telemetry.counter(
                "codex.transport.fallback_to_http",
                /*inc*/ 1,
                &[
                    ("from_wire_api", "responses_websocket"),
                    ("reason", reason),
                    ("http_status_code", status.as_deref().unwrap_or("none")),
                ],
            );
        }
        activated
    }

    /// Returns true if this failure switched the active WebSocket generation to HTTP.
    pub(crate) fn try_switch_fallback_transport(
        &mut self,
        session_telemetry: &SessionTelemetry,
        err: &CodexErr,
    ) -> bool {
        let cooldown = Instant::now() + WEBSOCKET_FALLBACK_COOLDOWN;
        let deadline = err
            .retry_after()
            .map_or(cooldown, |advice| cooldown.max(advice.deadline()));
        self.websocket_session.reset(Some("other"));
        self.force_http_fallback(HttpFallback::Until(deadline), session_telemetry, err)
    }
}
