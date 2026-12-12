//! OpenAI inference billing is local to a loaded thread. Each credential has its own
//! transport, continuation and auth owner. The thread's login and model never change.

use super::*;
use crate::CodexThread;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use chrono::Utc;
use codex_login::read_openai_api_key_from_env;
use codex_model_provider::RemoteCompactionSupport;
use codex_model_provider::create_model_provider;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_protocol::error::UsageLimitReachedError;
use codex_protocol::openai_models::is_native_runtime_model;
use codex_protocol::protocol::OpenaiBillingMode;
use codex_protocol::protocol::RateLimitReachedType;
use codex_protocol::protocol::WarningEvent;

#[derive(Debug, Default)]
pub(super) struct Billing {
    mode: OpenaiBillingMode,
    api: Option<Arc<ModelClientState>>,
    owner: Option<AuthOwner>,
    blocked_until: Option<i64>,
    blocked_turn: Option<String>,
    using_api: bool,
    warned: bool,
    // Only replay reasoning on the route that produced it.
    pub(super) reasoning_ids: std::collections::HashSet<ResponseItemId>,
}

impl Billing {
    // Login can complete or change after thread/start. A new account has its own quota.
    fn api_for(&mut self, client: &ModelClient, model: &str) -> Option<Arc<ModelClientState>> {
        let api = self.api.as_ref()?;
        if model == "gpt-reserve" || is_native_runtime_model(model) {
            return None;
        }
        if self.owner.as_ref().is_none_or(|owner| !owner.is_current()) {
            let manager = client.auth_manager()?;
            let auth = manager.auth_cached()?;
            if !matches!(
                auth.api_auth_mode(),
                AuthMode::Chatgpt | AuthMode::ChatgptAuthTokens
            ) || auth.is_fedramp_account()
            {
                return None;
            }
            self.owner = Some(manager.auth_owner_for(&auth)?);
            self.blocked_until = None;
            self.blocked_turn = None;
        }
        Some(Arc::clone(api))
    }

    fn needs_api(&self, turn: Option<&str>) -> bool {
        match self.mode {
            OpenaiBillingMode::Subscription => false,
            OpenaiBillingMode::Api => true,
            OpenaiBillingMode::Auto => {
                self.blocked_until
                    .is_some_and(|reset| reset > Utc::now().timestamp())
                    || (turn.is_some() && self.blocked_turn.as_deref() == turn)
            }
        }
    }
}

impl CodexThread {
    /// A verified account refresh can restore ChatGPT before the reported reset.
    pub fn chatgpt_usage_recovered(&self) {
        let mut billing = self.session.services.model_client.billing();
        billing.blocked_turn = None;
        billing.blocked_until = None;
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
        let (_, model) = self.config_and_model().await;
        let mut billing = client.billing();
        let api_available = billing.api_for(client, &model).is_some();
        if let Some(mode) = mode {
            if mode != OpenaiBillingMode::Subscription && !api_available {
                return Err("API billing requires a ChatGPT thread on the default OpenAI endpoint with OPENAI_API_KEY.".into());
            }
            billing.mode = mode;
            billing.using_api = billing.needs_api(None);
        }
        let using_api = if active.is_some() {
            billing.using_api
        } else {
            billing.needs_api(None)
        };
        let mode = if api_available {
            billing.mode
        } else {
            OpenaiBillingMode::Subscription
        };
        Ok((mode, api_available, api_available && using_api))
    }
}

impl ModelClient {
    // Build both transports with the same session settings, never with a custom provider URL.
    pub(crate) fn configure_openai_billing(
        &self,
        provider_id: &str,
        make_client: impl FnOnce(SharedModelProvider) -> Self,
    ) {
        if provider_id != OPENAI_PROVIDER_ID || self.state.provider.info().base_url.is_some() {
            return;
        }
        let Some(auth) = self.auth_manager() else {
            return;
        };
        let Some(key) = read_openai_api_key_from_env() else {
            return;
        };
        let provider = create_model_provider(
            ModelProviderInfo::create_openai_provider(/*base_url*/ None),
            Some(AuthManager::from_api_key(&key, auth.runtime_config())),
        );
        let mut billing = self.billing();
        billing.api = Some(make_client(provider).state);
        billing.mode = OpenaiBillingMode::Auto;
    }

    pub(super) fn billing(&self) -> std::sync::MutexGuard<'_, Billing> {
        self.billing.lock().expect("billing lock")
    }
}

impl ModelClientSession {
    pub(crate) fn observe_api_reasoning(&self, item: &ResponseItem) {
        if self.using_api_billing()
            && let ResponseItem::Reasoning { id: Some(id), .. } = item
        {
            self.client.billing().reasoning_ids.insert(id.clone());
        }
    }

    pub(crate) fn using_api_billing(&self) -> bool {
        self.client.api_billing
    }
}

impl Session {
    /// Identify the current route only on a terminal failure. A saved login may
    /// differ from the server login; never assume that it actually changed.
    pub(crate) fn billing_recovery(&self, turn: &TurnContext, err: &CodexErr) -> Option<String> {
        let provider = turn.provider.info();
        if is_native_runtime_model(&turn.model_info().slug) {
            return None;
        }
        let refresh = format!(
            "/refresh in the TUI or sen refresh {} on the daemon host",
            self.thread_id
        );
        let (auth, hint) = if provider.env_key.as_deref() == Some("OPENAI_API_KEY")
            && provider.base_url.as_deref() == Some("https://api.openai.com/v1")
        {
            (AuthMode::ApiKey, "This provider uses OPENAI_API_KEY. To use ChatGPT, start a chat with the openai provider.".to_string())
        } else if provider.supports_codex_backend_routes()
            && codex_model_provider::provider_uses_first_party_auth_path(provider)
        {
            let client = &self.services.model_client;
            let login = client.auth_manager()?.auth_mode()?;
            let billing = client.billing();
            match login {
                AuthMode::ApiKey => (login, format!("The server is using an API key, not ChatGPT. If you changed your login, run {refresh}.")),
                AuthMode::Chatgpt if billing.using_api && billing.mode == OpenaiBillingMode::Api =>
                    (AuthMode::ApiKey, "API only is selected. Switch to ChatGPT in /model to use your subscription.".to_string()),
                AuthMode::Chatgpt if billing.using_api =>
                    (AuthMode::ApiKey, format!("SEN fell back to OPENAI_API_KEY after a ChatGPT limit. To recheck ChatGPT usage, run {refresh}.")),
                AuthMode::Chatgpt => (login, format!("If your login or usage changed, run {refresh}.")),
                _ => return None,
            }
        } else {
            return None;
        };

        let reason = match (auth, err.details()) {
            (AuthMode::ApiKey, CodexErrorDetails::QuotaExceeded) =>
                "OpenAI API quota exhausted. Check the API balance and organization limits. ChatGPT credits are separate.".to_string(),
            (AuthMode::ApiKey, CodexErrorDetails::UsageLimitReached(limit)) => {
                let retry = limit.resets_at.map_or_else(|| "later".to_string(), |time| format!("at {time}"));
                format!("OpenAI API usage limit reached. Check API billing or retry {retry}.")
            }
            (_, CodexErrorDetails::APISpendLimitExceeded(_)) => format!("{err} Check API billing limits."),
            (_, CodexErrorDetails::UsageNotIncluded) => "Your plan does not include this usage. Check your plan or switch accounts.".to_string(),
            (AuthMode::ApiKey, CodexErrorDetails::UnexpectedStatus(response)) if response.status == http::StatusCode::UNAUTHORIZED =>
                "OpenAI rejected the API key (HTTP 401). Check the key or sign in again.".to_string(),
            (AuthMode::ApiKey, _) => format!("OpenAI API: {err}"),
            _ => format!("ChatGPT: {err}"),
        };
        Some(format!("{reason} {hint}"))
    }

    // Text summaries remain readable across organizations.
    pub(crate) fn remote_compaction(&self, turn: &TurnContext) -> RemoteCompactionSupport {
        let client = &self.services.model_client;
        let mut billing = client.billing();
        if billing.mode != OpenaiBillingMode::Subscription
            && billing.api_for(client, &turn.model_info().slug).is_some()
        {
            RemoteCompactionSupport::Unsupported
        } else {
            turn.provider.capabilities().remote_compaction
        }
    }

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
        let warn = {
            let mut billing = client.billing();
            let Some(api) = billing.api_for(client, &turn.model_info().slug) else {
                if billing.mode == OpenaiBillingMode::Api || session.using_api_billing() {
                    return Err(CodexErr::InvalidRequest(
                        "API billing is unavailable for this account or model. Select ChatGPT in /model, or run /refresh if you changed your login.".into(),
                    ));
                }
                return Ok(false);
            };
            if let Some(limit) = rejection {
                if session.client.api_billing
                    || billing.mode != OpenaiBillingMode::Auto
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
                    .filter(|reset| *reset > Utc::now().timestamp());
                billing.blocked_turn = billing.blocked_until.is_none().then(|| turn.sub_id.clone());
            }
            let using_api = rejection.is_some() || billing.needs_api(Some(&turn.sub_id));
            let warn = using_api && !billing.warned;
            billing.warned |= using_api;
            billing.using_api = using_api;
            if session.using_api_billing() != using_api {
                let mut routed = client.clone();
                if using_api {
                    routed.state = api;
                    routed.api_billing = true;
                }
                *session = routed.new_session();
            }
            warn
        };
        if warn {
            self.send_event(
                turn,
                EventMsg::Warning(WarningEvent {
                    message: "Using OPENAI_API_KEY for this thread. API usage is billed separately. Change billing in /model.".into(),
                }),
            )
            .await;
        }
        Ok(rejection.is_some())
    }
}
