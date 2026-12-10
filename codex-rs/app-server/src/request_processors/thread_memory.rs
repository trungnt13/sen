//! Reads the active memory summary for a loaded thread.

use super::*;
use codex_app_server_protocol::ThreadMemoryReadParams;
use codex_app_server_protocol::ThreadMemoryReadResponse;
use codex_protocol::MEMORIES_DIRECTORY;

impl ThreadRequestProcessor {
    pub(crate) async fn thread_memory_read(
        &self,
        params: ThreadMemoryReadParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let (_, thread) = self.load_thread(&params.thread_id).await?;
        let config = thread.config().await;
        let summary =
            if config.features.enabled(Feature::MemoryTool) && config.memories.use_memories {
                tokio::fs::read_to_string(
                    config
                        .codex_home
                        .join(MEMORIES_DIRECTORY)
                        .join("memory_summary.md"),
                )
                .await
                .ok()
                .filter(|summary| !summary.trim().is_empty())
            } else {
                None
            };
        Ok(Some(ThreadMemoryReadResponse { summary }.into()))
    }
}
