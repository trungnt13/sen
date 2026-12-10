#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpRuntimeRefreshEvent {
    pub thread_id: String,
    pub reasons: Vec<String>,
    pub occurred_at_ms: u64,
}
