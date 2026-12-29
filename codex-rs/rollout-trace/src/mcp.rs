use serde_json::Value as JsonValue;

/// MCP trace handle that preserves outgoing metadata in SEN.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct McpCallTraceContext;

impl McpCallTraceContext {
    pub fn disabled() -> Self {
        Self
    }

    pub fn add_request_meta(&self, meta: Option<JsonValue>) -> Option<JsonValue> {
        meta
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::McpCallTraceContext;

    #[test]
    fn disabled_mcp_trace_leaves_request_meta_unchanged() {
        let meta = Some(json!({"source": "test"}));

        assert_eq!(
            McpCallTraceContext::disabled().add_request_meta(meta.clone()),
            meta
        );
    }
}
