//! Local execution of the model-facing notes and history tools.
use crate::notes::Notes;
use crate::requests::Namespace;
use crate::tools::ToolResponse;
use codex_core::ThreadManager;
use codex_protocol::AgentPath;
use codex_protocol::SessionId;
use codex_protocol::ThreadId;
use codex_tools::ToolExposure;
use codex_utils_output_truncation::TruncationPolicy;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use std::future::Future;
use std::sync::Arc;
use std::sync::Weak;

/// Metadata shared by schema registration and local execution. The catalog may override
/// model-facing descriptions and parameters, while the endpoint stays harness-owned.
pub(crate) trait Request: DeserializeOwned + JsonSchema + Send + Sync + 'static {
    const NAMESPACE: Namespace;
    const NAME: &'static str;
    const PARALLEL: bool = true;
}

/// Executes each tool using the wire representation its backend can read. The local backend accepts typed requests.
pub(crate) trait Backend: Clone + Send + Sync + 'static {
    const EXPOSURE: ToolExposure;
    type Input<R: Request>: DeserializeOwned + Send;
}

/// Implements one operation. Each backend chooses its result type for this request.
pub(crate) trait Handle<R: Request>: Backend {
    type Output: ToolResponse;

    fn handle(
        &self,
        budget: TruncationPolicy,
        input: Self::Input<R>,
    ) -> impl Future<Output = Result<Self::Output, String>> + Send;
}

#[derive(Clone)]
pub(crate) struct LocalBackend {
    pub(crate) manager: Weak<ThreadManager>,
    pub(crate) notes: Arc<Notes>,
    pub(crate) session: SessionId,
    pub(crate) thread: ThreadId,
    pub(crate) agent: AgentPath,
}

impl Backend for LocalBackend {
    const EXPOSURE: ToolExposure = ToolExposure::DirectModelOnly;
    type Input<R: Request> = R;
}

impl LocalBackend {
    pub(crate) async fn resolve(&self, agent: &str) -> Result<ThreadId, String> {
        let path = self.agent.resolve(agent)?;
        if path == self.agent {
            return Ok(self.thread);
        }
        let manager = self.manager.upgrade().ok_or("Session has closed")?;
        let caller = manager
            .get_thread(self.thread)
            .await
            .map_err(|e| e.to_string())?;
        let target = caller
            .resolve_agent_reference(path.as_str())
            .await
            .map_err(|e| e.to_string())?;
        let root = ThreadId::from(self.session);
        if target != root
            && !manager
                .list_agent_subtree_thread_ids(root)
                .await
                .map_err(|e| e.to_string())?
                .contains(&target)
        {
            return Err("Agent is outside this session".into());
        }
        Ok(target)
    }
}
