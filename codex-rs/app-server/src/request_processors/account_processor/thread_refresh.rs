use super::*;
use crate::request_processors::thread_input::ensure_direct_input_allowed;
use codex_app_server_protocol::ThreadRefreshParams;
use codex_app_server_protocol::ThreadRefreshResponse;
use codex_protocol::auth::AuthMode;

impl AccountRequestProcessor {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn thread_refresh(
        &self,
        params: ThreadRefreshParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let id = ThreadId::from_string(&params.thread_id)
            .map_err(|_| invalid_request("Invalid thread ID. Copy the ID from /status."))?;
        let thread = self.thread_manager.get_thread(id).await.map_err(|_| {
            invalid_request(format!("Thread {id} is not loaded. Open it and retry."))
        })?;
        ensure_direct_input_allowed(&thread).await?;
        if thread.has_active_turn().await {
            return Err(invalid_request("Turn in progress. Retry when idle."));
        }

        // Reload the same credential owner as app/list, never a provider's separate API client.
        let manager = thread.mcp_manager().auth_manager();
        let shared = Arc::ptr_eq(&manager, &self.auth_manager);
        let changed = manager.reload_with_cached_auth().await.map_err(|err| {
            internal_error(format!(
                "Cannot reload saved authentication ({}). Check the login store and retry.",
                err.kind()
            ))
        })?;
        let changes = manager.auth_change_state_receiver();
        let owner = changes.borrow().owner_generation;
        let mut warnings = Vec::new();
        if changed && shared {
            self.reload_workspace_config().await;
            self.model_catalog.invalidate().await;
            self.outgoing
                .send_account_notification(
                    /*connection_id*/ None,
                    &changes,
                    owner,
                    AccountNotification::Updated(self.current_account_updated_notification()),
                )
                .await;
        }

        let (current, model) = thread.config_and_model().await;
        let openai = provider_uses_first_party_auth_path(&current.model_provider)
            && !codex_protocol::openai_models::is_native_runtime_model(&model);
        if shared
            && (current.model_provider.usage_url.is_some()
                || openai && manager.current_auth_uses_codex_backend())
        {
            let read = self.get_account_rate_limits_response(GetAccountRateLimitsParams {
                thread_id: Some(params.thread_id),
                exclude_reset_credit_details: true,
                ..Default::default()
            });
            match tokio::time::timeout(Duration::from_secs(10), Box::pin(read)).await {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => warnings.push(format!("Usage: {}. Check /status.", err.message)),
                Err(_) => warnings.push("Usage timed out. Check /status and retry.".into()),
            }
        }
        let summary = match manager.auth_mode() {
            Some(AuthMode::Chatgpt) if openai => {
                let (_, _, api) = thread.openai_billing(None).await.map_err(invalid_request)?;
                let route = if api { "API key" } else { "ChatGPT" };
                format!("Server login: ChatGPT · Route: {route}")
            }
            Some(AuthMode::ApiKey) if openai => "Server login: API key".into(),
            None if openai => "No saved login. Run sen login and refresh again.".into(),
            _ => format!("Provider: {}", current.model_provider_id),
        };
        let next = self
            .config_manager
            .load_latest_config_with_session_layers(&current.config_layer_stack, &current.cwd)
            .await;
        match next {
            Ok(next) => match Box::pin(thread.refresh_runtime_inputs(current, next)).await {
                Ok(messages) => warnings.extend(messages),
                Err(err) => warnings.push(format!("Runtime refresh failed: {err}")),
            },
            Err(err) => {
                thread.disable_mcp_enterprise_auth().await;
                // TOML diagnostics can include the source line, including credentials.
                let kind = err.kind();
                let location = crate::config_error_location(&err)
                    .map(|(path, range)| {
                        format!("{path}:{}:{}", range.start.line, range.start.column)
                    })
                    .unwrap_or_else(|| "config.toml".into());
                warnings.push(format!("Configuration load failed ({kind}). Check {location} and retry. Instructions, skills and tools were not refreshed."));
            }
        }
        if changes.borrow().owner_generation != owner {
            return Err(invalid_request("Account changed during refresh. Retry."));
        }
        Ok(Some(ThreadRefreshResponse { summary, warnings }.into()))
    }
}
