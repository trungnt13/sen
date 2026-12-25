use std::sync::Arc;

use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::SkillsChangedNotification;
use codex_core::McpRefreshReason;
use codex_core::ThreadManager;
use codex_core_plugins::EffectivePluginsChange;

use crate::outgoing_message::OutgoingMessageSender;

pub(crate) fn effective_plugins_changed_callback(
    thread_manager: Arc<ThreadManager>,
    outgoing: Arc<OutgoingMessageSender>,
) -> Arc<dyn Fn(EffectivePluginsChange) + Send + Sync> {
    Arc::new(move |change| {
        thread_manager.plugins_manager().clear_cache();
        thread_manager.skills_service().clear_cache();

        // Plugin roots aren't watched, and installed metadata alone can make cached skills visible.
        let outgoing = Arc::clone(&outgoing);
        tokio::spawn(async move {
            outgoing
                .send_server_notification(ServerNotification::SkillsChanged(
                    SkillsChangedNotification {},
                ))
                .await;
        });

        if change.manual_refresh_pending {
            return;
        }
        let refresh_thread_manager = Arc::clone(&thread_manager);
        let reason = change.metadata_change_id.map_or(
            McpRefreshReason::EffectivePluginsChanged,
            McpRefreshReason::InstalledPluginMetadata,
        );
        tokio::spawn(async move {
            refresh_thread_manager
                .invalidate_mcp_runtimes_for(reason)
                .await;
            refresh_thread_manager.refresh_hook_runtimes().await;
        });
    })
}
