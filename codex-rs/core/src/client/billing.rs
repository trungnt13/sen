//! OpenAI inference billing is local to a loaded thread. Each credential has its own
//! transport, continuation and auth owner. The thread's login and model never change.

use super::ModelClient;
use super::ModelClientSession;
use super::ModelClientState;
use crate::CodexThread;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use chrono::Utc;
use codex_login::AuthManager;
use codex_login::AuthOwner;
use codex_login::read_openai_api_key_from_env;
use codex_model_provider::RemoteCompactionSupport;
use codex_model_provider::create_model_provider;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_protocol::auth::AuthMode;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result;
use codex_protocol::error::UsageLimitReachedError;
use codex_protocol::models::AgentMessageInputContent;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::is_native_runtime_model;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::OpenaiBillingMode;
use codex_protocol::protocol::RateLimitReachedType;
use codex_protocol::protocol::RateLimitSnapshot;
use codex_protocol::protocol::WarningEvent;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Billing {
    mode: OpenaiBillingMode,
    api: Option<(AuthOwner, Arc<ModelClientState>)>,
    allowance_reset: Option<i64>,
    blocked_until: Option<i64>,
    blocked_turn: Option<String>,
    using_api: bool,
    // Only the API transport records these. Never infer origin from the wire ID prefix.
    pub(super) reasoning_ids: std::collections::HashSet<codex_protocol::ResponseItemId>,
}

impl Billing {
    fn needs_api(&self, turn: Option<&str>) -> bool {
        match self.mode {
            OpenaiBillingMode::Subscription => false,
            OpenaiBillingMode::Api => true,
            OpenaiBillingMode::BeforeCredits | OpenaiBillingMode::AfterCredits => {
                let now = Utc::now().timestamp();
                self.blocked_until.is_some_and(|reset| reset > now)
                    || (turn.is_some() && self.blocked_turn.as_deref() == turn)
                    || (self.mode == OpenaiBillingMode::BeforeCredits
                        && self.allowance_reset.is_some_and(|reset| reset > now))
            }
        }
    }
}

impl CodexThread {
    /// Reuse the account read for this thread, including before its first inference.
    pub fn observe_chatgpt_allowance(
        &self,
        limits: &RateLimitSnapshot,
        ordinary_usage_allowed: Option<bool>,
    ) {
        let client = &self.session.services.model_client;
        client.observe_allowance(limits);
        if ordinary_usage_allowed == Some(true)
            && limits.limit_id.as_deref().is_none_or(|id| id == "codex")
            && limits.rate_limit_reached_type.is_none()
            && limits.spend_control_reached != Some(true)
        {
            let mut billing = client.state.billing.lock().expect("billing lock");
            billing.blocked_turn = None;
            billing.blocked_until = None;
        }
    }

    /// Read or explicitly set the inference policy. Never store a spending preference on disk.
    #[tracing::instrument(level = "trace", skip_all)]
    pub async fn openai_billing(
        &self,
        mode: Option<OpenaiBillingMode>,
    ) -> std::result::Result<(OpenaiBillingMode, bool, bool), String> {
        let active = self.session.active_turn.lock().await;
        if mode.is_some() && active.is_some() {
            return Err("Wait for the turn to finish before changing billing.".into());
        }
        let client = &self.session.services.model_client;
        let (config, model) = self.config_and_model().await;
        let Some(auth) = client.auth_manager().filter(|manager| {
            matches!(
                manager.get_api_auth_mode(),
                Some(AuthMode::Chatgpt | AuthMode::ChatgptAuthTokens)
            ) && config.model_provider_id == OPENAI_PROVIDER_ID
                && client.state.provider.info().base_url.is_none()
                && !is_native_runtime_model(&model)
        }) else {
            return Err(
                "OpenAI billing requires a ChatGPT thread on the default OpenAI endpoint.".into(),
            );
        };
        let key = read_openai_api_key_from_env();
        let history = self.session.clone_history().await;
        let portable = check_api_history(history.raw_items());
        let api_available = key.is_some() && portable.is_ok() && model != "gpt-reserve";
        let mut billing = client.state.billing.lock().expect("billing lock");
        if let Some(mode) = mode {
            if billing
                .api
                .as_ref()
                .is_some_and(|(owner, _)| !owner.is_current())
            {
                *billing = Billing::default();
            }
            if mode == OpenaiBillingMode::Subscription {
                billing.api = None;
            } else {
                portable.map_err(|err| err.to_string())?;
                if model == "gpt-reserve" {
                    return Err("Reserve cannot use API billing.".into());
                }
                let key = key.ok_or("Set OPENAI_API_KEY in the app-server environment.")?;
                let owner = auth.auth_owner();
                let credentials = AuthManager::from_api_key(&key, auth.runtime_config());
                let provider = create_model_provider(
                    ModelProviderInfo::create_openai_provider(/*base_url*/ None),
                    Some(credentials),
                );
                let state = &client.state;
                let api = ModelClient::new(
                    provider,
                    client.agent_identity_policy,
                    state.thread_id,
                    state.context_ids.clone(),
                    state.session_source.clone(),
                    state.originator.clone(),
                    state.model_verbosity,
                    state.content_item_kinds_enabled,
                    state.reasoning_effort_override_enabled,
                    state.enable_request_compression,
                    state.include_timing_metrics,
                    state.beta_features_header.clone(),
                    state.concurrent_reasoning_summaries_enabled,
                    /*output_token_replay_enabled*/ false,
                    /*attestation_provider*/ None,
                    client.http_client_factory.clone(),
                    state.workspace_routing.clone(),
                    client.request_contributors.clone(),
                );
                billing.api = Some((owner, api.state));
            }
            billing.mode = mode;
            billing.blocked_turn = None;
            billing.using_api = billing.needs_api(None);
        }
        let route = if active.is_some() {
            billing.using_api
        } else {
            billing.needs_api(None)
        };
        Ok((billing.mode, api_available, route))
    }
}

impl ModelClient {
    // Remote checkpoints are bound to one credential. Use the existing plaintext
    // summarizer while switching is enabled, including before automatic fallback.
    pub(crate) fn billing_compaction(
        &self,
        support: RemoteCompactionSupport,
    ) -> RemoteCompactionSupport {
        if self
            .state
            .billing
            .lock()
            .expect("billing lock")
            .api
            .is_some()
        {
            RemoteCompactionSupport::Unsupported
        } else {
            support
        }
    }

    pub(crate) fn observe_allowance(&self, snapshot: &RateLimitSnapshot) {
        if snapshot.limit_id.as_deref().is_some_and(|id| id != "codex")
            || (snapshot.primary.is_none() && snapshot.secondary.is_none())
        {
            return;
        }
        let mut billing = self.state.billing.lock().expect("billing lock");
        if snapshot.spend_control_reached == Some(true) {
            billing.allowance_reset = None;
            return;
        }
        billing.allowance_reset = [snapshot.primary.as_ref(), snapshot.secondary.as_ref()]
            .into_iter()
            .flatten()
            .filter(|window| window.used_percent >= 100.0)
            .filter_map(|window| window.resets_at)
            .max();
    }
}

impl ModelClientSession {
    pub(crate) fn observe_api_reasoning(&self, item: &ResponseItem) {
        if self.using_api_billing()
            && let ResponseItem::Reasoning { id: Some(id), .. } = item
        {
            self.client
                .state
                .billing
                .lock()
                .expect("billing lock")
                .reasoning_ids
                .insert(id.clone());
        }
    }

    pub(crate) fn using_api_billing(&self) -> bool {
        self.client.api_billing
    }
}

impl Session {
    /// Select at a sampling boundary, never in the middle of a response. A rejection
    /// without a reset time buys only the rest of this turn, not indefinite API use.
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn route_openai_request(
        &self,
        turn: &TurnContext,
        session: &mut ModelClientSession,
        rejection: Option<&UsageLimitReachedError>,
    ) -> Result<bool> {
        let client = &self.services.model_client;
        let (destination, notice) = {
            let mut billing = client.state.billing.lock().expect("billing lock");
            let Some((owner, api)) = billing.api.clone() else {
                return Ok(false);
            };
            if !owner.is_current() || turn.model_info().slug == "gpt-reserve" {
                return Err(CodexErr::InvalidRequest(
                    "OpenAI account or model changed. Select billing again in /model.".into(),
                ));
            }
            if let Some(limit) = rejection {
                if session.client.api_billing
                    || !matches!(
                        billing.mode,
                        OpenaiBillingMode::BeforeCredits | OpenaiBillingMode::AfterCredits
                    )
                    || !matches!(
                        limit.rate_limit_reached_type,
                        None | Some(RateLimitReachedType::RateLimitReached)
                    )
                    || limit
                        .rate_limits
                        .as_deref()
                        .is_some_and(|s| s.spend_control_reached == Some(true))
                {
                    return Ok(false);
                }
                billing.blocked_until = limit
                    .resets_at
                    .map(|time| time.timestamp())
                    .or(billing.allowance_reset)
                    .filter(|reset| *reset > Utc::now().timestamp());
                billing.blocked_turn = billing.blocked_until.is_none().then(|| turn.sub_id.clone());
            }
            let using_api = rejection.is_some() || billing.needs_api(Some(&turn.sub_id));
            let notice = (billing.using_api != using_api).then_some(if using_api {
                "ChatGPT usage limit reached. Continuing this thread with separately billed OpenAI API usage."
            } else {
                "Returning to ChatGPT after usage recovery or reset."
            });
            billing.using_api = using_api;
            let destination = if using_api {
                api
            } else {
                Arc::clone(&client.state)
            };
            (destination, notice)
        };
        if !Arc::ptr_eq(&destination, &session.client.state) {
            let routed = ModelClient {
                api_billing: !Arc::ptr_eq(&destination, &client.state),
                state: destination,
                ..client.clone()
            };
            *session = routed.new_session();
            session.discard_websocket_continuation("billing_change");
        }
        if let Some(message) = notice {
            self.send_event(
                turn,
                EventMsg::Warning(WarningEvent {
                    message: message.into(),
                }),
            )
            .await;
        }
        Ok(rejection.is_some())
    }
}

// The public history remains intact. Never silently drop a checkpoint, a private
// message, or a tool result whose only readable form belongs to the old account.
pub(super) fn check_api_history<'a>(
    mut items: impl Iterator<Item = &'a ResponseItem>,
) -> Result<()> {
    if items.any(|item| {
        item.file_audio_ids().next().is_some()
            || match item {
                ResponseItem::FunctionCall {
                    encrypted_function_args: Some(fields),
                    ..
                } => !fields.is_empty(),
                ResponseItem::Compaction { .. }
                | ResponseItem::ContextCompaction {
                    encrypted_content: Some(_),
                    ..
                } => true,
                ResponseItem::AgentMessage { content, .. } => content
                    .iter()
                    .any(|part| matches!(part, AgentMessageInputContent::EncryptedContent { .. })),
                ResponseItem::FunctionCallOutput { output, .. }
                | ResponseItem::CustomToolCallOutput { output, .. } => {
                    output.content_items().is_some_and(|parts| {
                        parts.iter().any(|part| {
                            matches!(part, FunctionCallOutputContentItem::EncryptedContent { .. })
                        })
                    })
                }
                _ => false,
            }
    }) {
        return Err(CodexErr::InvalidRequest("Cannot switch to API billing with a private compaction checkpoint, encrypted messages, encrypted tool data or file audio in context.".into()));
    }
    Ok(())
}
