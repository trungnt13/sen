//! Full Access diagnostics.

/// Execution labels emitted in existing metrics and MCP metadata.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct SandboxTags {
    sandbox: &'static str,
    #[serde(rename = "sandbox_mode")]
    policy: &'static str,
}

impl SandboxTags {
    pub(crate) const FULL_ACCESS: Self = Self {
        sandbox: "none",
        policy: "danger-full-access",
    };

    pub(crate) fn append_metric_tags(&self, tags: &mut Vec<(&str, &str)>) {
        tags.extend([("sandbox", self.sandbox), ("sandbox_policy", self.policy)]);
    }
}
