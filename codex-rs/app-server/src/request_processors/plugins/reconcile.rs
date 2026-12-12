//! Exposes shared installed-plugin reconciliation with hook lifecycle updates.

use super::*;
use crate::request_serialization::RequestSerializationAccess;
use crate::request_serialization::RequestSerializationQueueKey;
use crate::request_serialization::RequestSerializationQueues;
use codex_app_server_protocol::PluginReconcileChangedPlugin;
use codex_app_server_protocol::PluginReconcileParams;
use codex_app_server_protocol::PluginReconcileResponse;

impl PluginRequestProcessor {
    #[tracing::instrument(level = "debug", skip_all, fields(reason = ?params.reason))]
    pub(crate) async fn plugin_reconcile(
        &self,
        params: PluginReconcileParams,
        request_serialization_queues: &RequestSerializationQueues,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let config = self.load_latest_config(/*fallback_cwd*/ None).await?;
        let plugins_input = config.plugins_config_input();
        let auth = self.auth_manager.auth().await;
        if !plugins_input.plugins_enabled
            || !auth.as_ref().is_some_and(CodexAuth::uses_codex_backend)
        {
            return Ok(Some(PluginReconcileResponse::default().into()));
        }

        // Match background bundle sync: remote_plugin controls catalog visibility, not sync.
        // The shared reconciler owns synchronization, auth checks, and cache publication.
        let outcome = self
            .thread_manager
            .plugins_manager()
            .reconcile_remote_installed_plugins_with_notify(
                &plugins_input,
                auth.as_ref(),
                Some(self.effective_plugins_changed_callback()),
            )
            .await
            .map_err(|err| {
                internal_error(format!(
                    "failed to reconcile remote installed plugins: {err}"
                ))
            })?;

        let hooks_changed = outcome
            .changed_plugins
            .iter()
            .any(|plugin| plugin.capabilities.has_hooks);
        // Serialize cleanup-handler refresh with config writes, after the bundle writer gate.
        if hooks_changed {
            let manager = Arc::clone(&self.thread_manager);
            let (complete, completion) = tokio::sync::oneshot::channel();
            request_serialization_queues
                .enqueue_background(
                    RequestSerializationQueueKey::Global("config"),
                    RequestSerializationAccess::Exclusive,
                    async move {
                        manager.refresh_hook_runtimes().await;
                        let _ = complete.send(());
                    },
                )
                .await;
            completion.await.map_err(|err| {
                internal_error(format!("plugin cleanup refresh was cancelled: {err}"))
            })?;
        }

        Ok(Some(
            PluginReconcileResponse {
                changed_plugins: outcome
                    .changed_plugins
                    .into_iter()
                    .map(|plugin| PluginReconcileChangedPlugin {
                        id: plugin.plugin_id,
                        has_mcps: plugin.capabilities.has_mcps,
                        has_apps: plugin.capabilities.has_apps,
                        has_hooks: plugin.capabilities.has_hooks,
                        has_skills: plugin.capabilities.has_skills,
                    })
                    .collect(),
                failed_remote_plugin_ids: outcome.failed_remote_plugin_ids,
                failed_materialization_remote_plugin_ids: outcome
                    .failed_materialization_remote_plugin_ids,
            }
            .into(),
        ))
    }
}
