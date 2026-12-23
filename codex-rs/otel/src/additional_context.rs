/// Aggregate selection diagnostics for submitted additional context, before truncation.
#[derive(Default)]
pub struct AdditionalContextVolume {
    pub eligible_count: usize,
    pub eligible_bytes: usize,
    pub deferred_count: usize,
    pub deferred_bytes: usize,
}

impl AdditionalContextVolume {
    pub fn record(self) {
        if self.eligible_count == 0 {
            return;
        }
        tracing::event!(
            target: "codex_otel.log_only.additional_context",
            parent: None,
            tracing::Level::DEBUG,
            event.name = "codex.additional_context_volume",
            eligible_count = self.eligible_count,
            eligible_bytes = self.eligible_bytes,
            deferred_count = self.deferred_count,
            deferred_bytes = self.deferred_bytes,
        );
    }
}
