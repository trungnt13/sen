use super::session::Session;
use super::turn_context::TurnContext;
use crate::config::TokenBudgetConfig;
use crate::context::DeveloperInstructions;
use codex_features::Feature;
use codex_history::ContextTransitionActor;
use codex_protocol::ContextWindowId;
use codex_protocol::config_types::AutoCompactTokenLimitScope;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;

// Do not carry a request from a cancelled execution into its replacement.
struct RequestedReset(ContextWindowId, ContextTransitionActor);

pub(crate) enum ResetRequest {
    Run(ContextTransitionActor),
    /// Keep the window and send this to the agent.
    Stale(DeveloperInstructions),
}

/// A controller wake has no submission ID. Its first ordinary mail starts the turn.
pub(crate) struct FirstMailboxWake;

/// Local history identities, never inferred from a message's text.
#[derive(Clone, Default)]
pub(crate) struct TaskMail(pub(crate) std::collections::BTreeSet<u64>);

impl TurnContext {
    // Writers are serialized by turn admission or the history lock.
    pub(crate) fn record_task_mail(&self, sequence: u64) {
        let mut mail = self
            .extension_data
            .remove::<TaskMail>()
            .map(std::sync::Arc::unwrap_or_clone)
            .unwrap_or_default();
        mail.0.insert(sequence);
        self.extension_data.insert(mail);
    }

    pub(crate) fn reset_pending(&self) -> bool {
        self.extension_data.get::<RequestedReset>().is_some()
    }
}

impl Session {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn rearm_native_token_budget_reminders(&self, turn: &TurnContext) {
        turn.extension_data
            .remove::<super::note_status::SavingNote>();
        self.state.lock().await.rearm_token_budget_reminders();
    }

    pub(crate) async fn request_new_context_window(
        &self,
        turn: &TurnContext,
        actor: ContextTransitionActor,
    ) {
        let state = self.state.lock().await;
        let window = state.auto_compact_window_ids().window_id.clone();
        turn.extension_data.insert(RequestedReset(window, actor));
    }

    pub(crate) async fn previous_window_id(&self) -> Option<ContextWindowId> {
        self.state
            .lock()
            .await
            .auto_compact_window_ids()
            .previous_window_id
            .clone()
    }

    /// Whether work after the agent's request made its note stale. The request then
    /// must not run, because the fresh window would lose that work.
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn reset_request_is_stale(&self, turn: &TurnContext) -> bool {
        turn.extension_data
            .get::<RequestedReset>()
            .is_some_and(|request| request.1 == ContextTransitionActor::Agent)
            && turn.local_notes_available(&turn.capture_current_model_info())
            && self.note_status().await.needs_save()
    }

    pub(crate) async fn take_new_context_window_request(
        &self,
        turn: &TurnContext,
    ) -> Option<ResetRequest> {
        let stale = self.reset_request_is_stale(turn).await;
        let request = turn.extension_data.remove::<RequestedReset>()?;
        // Compaction may already have opened a new window.
        if self.state.lock().await.auto_compact_window_ids().window_id != request.0 {
            return None;
        }
        Some(if stale {
            ResetRequest::Stale(DeveloperInstructions::new(turn.with_note_tool_names(
                &turn.capture_current_model_info(),
                "Context was not reset, because work changed after you requested it. Update your note with memo.write_file, then call new_context as the next action.",
            )))
        } else {
            ResetRequest::Run(request.1)
        })
    }
}

#[derive(Debug)]
pub(crate) struct ContextWindowTokenStatus {
    // Full active context usage, independent of the configured auto-compact scope.
    pub(crate) active_context_tokens: i64,
    // Usage counted against `model_auto_compact_token_limit` for the current scope.
    pub(crate) auto_compact_scope_tokens: i64,
    pub(crate) auto_compact_scope_limit: Option<i64>,
    pub(crate) full_context_window_limit: Option<i64>,
    pub(crate) base_window_tokens_remaining: Option<i64>,
    pub(crate) auto_compact_window_prefill_tokens: Option<i64>,
    pub(crate) full_context_window_limit_reached: bool,
    pub(crate) token_limit_reached: bool,
    pub(crate) turn_end_compaction_threshold_reached: bool,
    pending_input_policy: PendingInputPolicy,
}

#[derive(Debug)]
enum PendingInputPolicy {
    Ignore,
    FullWindowOnly,
    FullWindowAndScope { buffered_limit: i64 },
}

impl ContextWindowTokenStatus {
    pub(crate) fn input_reaches_limit(&self, tokens: i64, already_compacted: bool) -> bool {
        let full_window_reached = self
            .full_context_window_limit
            .is_some_and(|limit| self.active_context_tokens.saturating_add(tokens) >= limit);
        match self.pending_input_policy {
            PendingInputPolicy::Ignore => false,
            PendingInputPolicy::FullWindowOnly => full_window_reached,
            PendingInputPolicy::FullWindowAndScope { buffered_limit } => {
                // A second compaction cannot make the pending text itself smaller.
                let skip_scope = already_compacted
                    && self
                        .auto_compact_scope_limit
                        .is_some_and(|limit| tokens >= limit);
                full_window_reached
                    || (!skip_scope
                        && self.auto_compact_scope_tokens.saturating_add(tokens) >= buffered_limit)
            }
        }
    }
}

fn tokens_remaining(limit: Option<i64>, used: i64) -> Option<i64> {
    limit.map(|limit| limit.saturating_sub(used).max(0))
}

pub(crate) async fn context_window_token_status(
    sess: &Session,
    turn_context: &TurnContext,
    model_info: &ModelInfo,
    token_budget: Option<&TokenBudgetConfig>,
) -> ContextWindowTokenStatus {
    let config = &turn_context.config;
    let state = sess.state.lock().await;
    let active_context_tokens = state.history.total_token_usage_for_compaction(
        config.features.enabled(Feature::FileImageTokenAccounting),
    );

    // Count either the full active context or only the tokens added after the initial prefix.
    let (auto_compact_scope_tokens, auto_compact_scope_limit, auto_compact_window_prefill_tokens) =
        match config.model_auto_compact_token_limit_scope {
            AutoCompactTokenLimitScope::Total => (
                active_context_tokens,
                model_info.auto_compact_token_limit(),
                None,
            ),
            AutoCompactTokenLimitScope::BodyAfterPrefix => {
                let window = state.auto_compact_window_snapshot();
                let baseline = window.prefill_input_tokens.unwrap_or(active_context_tokens);

                let scope_limit = config
                    .model_auto_compact_token_limit
                    .or_else(|| model_info.auto_compact_token_limit());
                (
                    active_context_tokens.saturating_sub(baseline),
                    scope_limit,
                    window.prefill_input_tokens,
                )
            }
        };

    // The model's full context window is a hard cap, independent of the auto-compaction scope.
    let full_context_window_limit = model_info.resolved_context_window().map(|context_window| {
        context_window.saturating_mul(model_info.effective_context_window_percent) / 100
    });

    // Report remaining tokens against the base (unbuffered) window, capped by the full context.
    let base_window_tokens_remaining = [
        tokens_remaining(auto_compact_scope_limit, auto_compact_scope_tokens),
        tokens_remaining(full_context_window_limit, active_context_tokens),
    ]
    .into_iter()
    .flatten()
    .min();

    // Only reserve the fallback buffer when there is a fallback prompt to use it.
    let auto_compact_fallback_buffer_tokens =
        token_budget.map_or(0, TokenBudgetConfig::fallback_buffer_tokens);
    let buffered_auto_compact_limit = auto_compact_scope_limit
        .map(|limit| limit.saturating_add(auto_compact_fallback_buffer_tokens));

    // Force compaction once the buffered window or the model's full context window is reached.
    let full_context_window_limit_reached =
        full_context_window_limit.is_some_and(|limit| active_context_tokens >= limit);
    let token_limit_reached = buffered_auto_compact_limit
        .is_some_and(|limit| auto_compact_scope_tokens >= limit)
        || full_context_window_limit_reached;
    let post_turn_percent = config.model_post_turn_compact_threshold_percent;
    let turn_end_compaction_threshold_reached = post_turn_percent > 0
        && (token_limit_reached
            || full_context_window_limit.is_some_and(|limit| {
                i128::from(active_context_tokens) * 100
                    >= i128::from(limit) * i128::from(post_turn_percent)
            }));

    // Keep unsampled instructions with their prompt. A budget reminder only
    // describes the old window: it may delay a soft reset, never a hard one.
    let mut input_scope_limit = buffered_auto_compact_limit;
    let can_compact_for_input = !state.history.annotated_items().is_empty()
        && !state.history.items_since_last_usage().any(|item| {
            if token_budget.is_some()
                && matches!(item, ResponseItem::Message { role, internal_chat_message_metadata_passthrough: Some(meta), .. }
                    if role == "developer" && matches!(meta.content_item_kinds.as_deref(), Some([kind])
                        if matches!(kind.as_str(), crate::context::TokenBudgetReminder::KIND | "compaction.auto_fallback_prompt")))
            {
                input_scope_limit = None;
                return false;
            }
            matches!(item, ResponseItem::Message { role, .. } if role == "developer")
                || matches!(
                    item,
                    ResponseItem::FunctionCallOutput { call_id: None, name: Some(name), .. }
                        if name == "proposed_plan"
                )
        });
    let pending_input_policy = match (can_compact_for_input, input_scope_limit) {
        (false, _) => PendingInputPolicy::Ignore,
        (true, None) => PendingInputPolicy::FullWindowOnly,
        (true, Some(buffered_limit)) => PendingInputPolicy::FullWindowAndScope { buffered_limit },
    };
    ContextWindowTokenStatus {
        pending_input_policy,
        active_context_tokens,
        auto_compact_scope_tokens,
        auto_compact_scope_limit,
        full_context_window_limit,
        base_window_tokens_remaining,
        auto_compact_window_prefill_tokens,
        full_context_window_limit_reached,
        token_limit_reached,
        turn_end_compaction_threshold_reached,
    }
}
