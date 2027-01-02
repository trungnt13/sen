//! Local execution of the model-facing notes and history tools.
use crate::notes::Notes;
use crate::requests::Namespace;
use codex_core::ThreadManager;
use codex_extension_api::ResponsesApiTool;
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
    type Response: JsonSchema;

    const NAMESPACE: Namespace;
    const NAME: &'static str;

    /// Returns the tool definition, generated once per process, before catalog overrides.
    fn bundled_tool() -> &'static ResponsesApiTool;
}

/// Executes each tool using the wire representation its backend can read. The local backend accepts typed requests.
pub(crate) trait Backend: Clone + Send + Sync + 'static {
    const EXPOSURE: ToolExposure;
    type Input<R: Request>: DeserializeOwned + Send;
}

/// Implement a single registered request and return its bounded JSON result.
pub(crate) trait Handle<R: Request>: Backend {
    fn handle(
        &self,
        budget: TruncationPolicy,
        input: Self::Input<R>,
    ) -> impl Future<Output = Result<serde_json::Value, String>> + Send;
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
    const EXPOSURE: ToolExposure = ToolExposure::CodeModeOnly;
    type Input<R: Request> = R;
}

impl LocalBackend {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn resolve(&self, agent: &str) -> Result<Option<ThreadId>, String> {
        let path = self.agent.resolve(agent)?;
        self.manager
            .upgrade()
            .ok_or("Session has closed")?
            .resolve_session_agent(self.session, &path)
            .await
            .map_err(|error| error.to_string())
    }
}
