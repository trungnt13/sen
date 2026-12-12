use super::*;
use crate::request_processors::thread_input::ensure_direct_input_allowed;
use codex_app_server_protocol::AccountRateLimitsUpdatedNotification;
use codex_app_server_protocol::ThreadRefreshParams;
use codex_app_server_protocol::ThreadRefreshResponse;
use codex_protocol::protocol::OpenaiBillingMode;

impl AccountRequestProcessor {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn thread_refresh(
        &self,
        params: ThreadRefreshParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let id = ThreadId::from_string(&params.thread_id).map_err(|err| {
            invalid_request(format!(
                "Invalid thread ID ({err}). Copy the ID from /status and retry."
            ))
        })?;
        let thread = self.thread_manager.get_thread(id).await.map_err(|_| {
            invalid_request(format!("Thread {id} is not loaded. Open it and retry."))
        })?;
        ensure_direct_input_allowed(&thread).await?;
        if thread.has_active_turn().await {
            return Err(invalid_request(
                "Wait for the turn to finish before refreshing.",
            ));
        }

        // Reload the same credential owner as app/list, never a provider's separate API client.
        let manager = thread.mcp_manager().auth_manager();
        let shared = Arc::ptr_eq(&manager, &self.auth_manager);
        let before = login(&manager);
        let changed = manager.reload_with_cached_auth().await.map_err(|err| {
            internal_error(format!(
                "Cannot reload saved authentication ({}). Check the login store and retry.",
                err.kind()
            ))
        })?;
        let changes = manager.auth_change_state_receiver();
        let owner = changes.borrow().owner_generation;
        let after = login(&manager);
        let mut lines = vec![if before == after {
            format!("Server login: {after}")
        } else {
            format!("Server login: {before} → {after}")
        }];
        let mut warnings = Vec::new();
        if changed && shared {
            self.config_manager
                .update_managed_config_loader(manager.clone(), &self.config);
            self.config_manager
                .sync_default_client_residency_requirement()
                .await;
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
        let provider_usage = current.model_provider.usage_url.is_some();
        if shared && (provider_usage || (openai && manager.current_auth_uses_codex_backend())) {
            let read = self.get_account_rate_limits_response(GetAccountRateLimitsParams {
                thread_id: Some(params.thread_id),
                exclude_reset_credit_details: true,
                ..Default::default()
            });
            match tokio::time::timeout(Duration::from_secs(10), Box::pin(read)).await {
                Ok(Ok(response)) if changes.borrow().owner_generation == owner => {
                    let rate_limits = response.rate_limits;
                    if provider_usage {
                        if let Some(spend) = rate_limits.individual_limit {
                            lines.push(format!(
                                "Provider usage: {} USD used · limit {}",
                                spend.used, spend.limit
                            ));
                        }
                    } else {
                        if let Some(window) = &rate_limits.primary {
                            lines.push(format!(
                                "ChatGPT usage: {}% used in primary window",
                                window.used_percent
                            ));
                        }
                        self.outgoing
                            .send_server_notification(ServerNotification::AccountRateLimitsUpdated(
                                AccountRateLimitsUpdatedNotification { rate_limits },
                            ))
                            .await;
                    }
                }
                Ok(Ok(_)) => return Err(invalid_request("Account changed during refresh. Retry.")),
                Ok(Err(err)) => {
                    warnings.push(format!("Usage: {}. Check /status and retry.", err.message))
                }
                Err(_) => warnings.push("Usage request timed out. Check /status and retry.".into()),
            }
        }
        if openai && manager.auth_mode() == Some(codex_protocol::auth::AuthMode::Chatgpt) {
            let (mode, _, api) = thread.openai_billing(None).await.map_err(invalid_request)?;
            let mode = match mode {
                OpenaiBillingMode::Subscription => "ChatGPT only",
                OpenaiBillingMode::Api => "API only",
                OpenaiBillingMode::Auto => "Auto",
            };
            let route = if api { "API key" } else { "ChatGPT" };
            lines.push(format!("Billing: {mode} · {route}"));
        } else if openai && manager.auth_mode() == Some(codex_protocol::auth::AuthMode::ApiKey) {
            lines.push("Billing: API key".into());
        } else if openai && manager.auth_mode().is_none() {
            warnings.push("No saved login. Run sen login, then refresh again.".into());
        } else {
            let provider = &current.model_provider_id;
            lines.push(match &current.model_provider.env_key {
                Some(key) => format!("Provider: {provider} · uses {key}, not the server login"),
                None => format!("Provider: {provider}"),
            });
        }

        let next = self
            .config_manager
            .load_latest_config_with_session_layers(&current.config_layer_stack, &current.cwd)
            .await;
        match next {
            Ok(next) => {
                let before = current.config_layer_stack.effective_config();
                let after = next.config_layer_stack.effective_config();
                match Box::pin(thread.refresh_runtime_inputs(current, next)).await {
                    Ok(report) => {
                        warnings.extend(report.warnings);
                        lines.push(config_summary(before, after));
                        if let Some(changed) = report.instructions_changed {
                            let status = if changed { "updated" } else { "unchanged" };
                            lines.push(format!("Instructions (AGENTS.md): {status}"));
                        }
                        let skills = report.skills.map_or_else(
                            || "host skills disabled".into(),
                            |n| format!("{n} skills enabled"),
                        );
                        lines.push(format!("Plugins reloaded · {skills}"));
                        if let Some(tools) = report.tools {
                            lines.push(format!("MCP and apps: {tools} tools available"));
                        }
                    }
                    Err(err) => warnings.push(format!("Runtime refresh failed: {err}")),
                }
            }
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
        Ok(Some(
            ThreadRefreshResponse {
                summary: lines.join("\n"),
                warnings,
            }
            .into(),
        ))
    }
}

fn login(manager: &AuthManager) -> String {
    use codex_protocol::auth::AuthMode;
    match manager.auth_mode() {
        Some(AuthMode::Chatgpt) => "ChatGPT".into(),
        Some(AuthMode::ApiKey) => "API key".into(),
        Some(mode) => mode.to_string(),
        None => "not signed in".into(),
    }
}

fn config_summary(before: toml::Value, after: toml::Value) -> String {
    if before == after {
        return "Configuration: unchanged".into();
    }
    // Only name keys, never configuration values. Runtime refresh preserves startup defaults.
    let mut keys = std::collections::BTreeSet::new();
    if let (Some(old), Some(new)) = (before.as_table(), after.as_table()) {
        for key in old.keys().chain(new.keys()) {
            if old.get(key) != new.get(key) {
                keys.insert(key.as_str());
            }
        }
    }
    let changed = keys.into_iter().collect::<Vec<_>>().join(", ");
    format!(
        "Configuration: reloaded ({changed}). Start a new chat for changes to model, provider or startup-only settings."
    )
}
