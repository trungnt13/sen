use super::session::Session;
use super::turn_context::TurnContext;
use crate::config::TokenBudgetConfig;
use codex_features::Feature;
use codex_protocol::AgentPath;
use codex_protocol::ContextWindowId;
use codex_protocol::config_types::AutoCompactTokenLimitScope;
use codex_protocol::items::MemoActivity;
use codex_protocol::items::MemoRecord;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use codex_tools::ToolName;
use codex_tools::ToolPayload;

// Do not carry a request from a cancelled execution into its replacement.
struct RequestedReset(ContextWindowId);

/// Only accepted local note writes from this execution can authorize retirement.
pub(crate) struct MementoCheckpoint {
    pub(crate) window_id: ContextWindowId,
    pub(crate) path: String,
}

/// Gate tool actions while continuing a task automatically after a reset.
pub(crate) struct PendingMementoRead(pub(crate) String);

impl TurnContext {
    pub(crate) fn reset_pending(&self) -> bool {
        self.extension_data.get::<RequestedReset>().is_some()
    }
}

impl Session {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn rearm_native_token_budget_reminders(&self) {
        self.state.lock().await.rearm_token_budget_reminders();
    }

    pub(crate) async fn request_new_context_window(&self, turn: &TurnContext) {
        let state = self.state.lock().await;
        let window = state.auto_compact_window_ids().window_id.clone();
        turn.extension_data.insert(RequestedReset(window));
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn observe_memento_receipt(
        &self,
        turn: &TurnContext,
        tool_name: &ToolName,
        payload: &ToolPayload,
        receipt: MemoRecord,
    ) {
        let ToolPayload::Function { arguments } = payload else {
            return;
        };
        if receipt.thread_id != self.thread_id() {
            return;
        }
        let Ok(args) = serde_json::from_str::<serde_json::Value>(arguments) else {
            return;
        };
        // Receipts also cover peer writes, but those cannot back a local rollover.
        let Some(mut path) = args["path"].as_str() else {
            return;
        };
        if path.starts_with('/') {
            let agent = turn
                .session_source
                .get_agent_path()
                .unwrap_or_else(AgentPath::root);
            let Some(relative) = path
                .strip_prefix(agent.as_str())
                .and_then(|path| path.strip_prefix("/notes/"))
            else {
                return;
            };
            path = relative;
        }
        match receipt.activity {
            MemoActivity::NoteUpdated
                if *tool_name == ToolName::namespaced("memo", "write_file") =>
            {
                if args["text"]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty())
                {
                    turn.extension_data.insert(MementoCheckpoint {
                        window_id: self.current_window().await.2,
                        path: path.to_owned(),
                    });
                } else if turn
                    .extension_data
                    .get::<MementoCheckpoint>()
                    .is_some_and(|checkpoint| checkpoint.path == path)
                {
                    turn.extension_data.remove::<MementoCheckpoint>();
                }
            }
            MemoActivity::NoteRead => {
                if turn
                    .extension_data
                    .get::<PendingMementoRead>()
                    .is_some_and(|pending| pending.0 == path)
                {
                    turn.extension_data.remove::<PendingMementoRead>();
                }
            }
            MemoActivity::Requested | MemoActivity::NoteUpdated => {}
        }
    }

    pub(crate) async fn previous_window_id(&self) -> Option<ContextWindowId> {
        self.state
            .lock()
            .await
            .auto_compact_window_ids()
            .previous_window_id
            .clone()
    }

    pub(crate) async fn take_new_context_window_request(&self, turn: &TurnContext) -> bool {
        let Some(request) = turn.extension_data.remove::<RequestedReset>() else {
            return false;
        };
        // Compaction may already have opened a new window.
        self.state.lock().await.auto_compact_window_ids().window_id == request.0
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
                // A second summary cannot make the pending text itself smaller.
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

    // Instructions injected just before the prompt belong to this turn. Don't let
    // the prompt estimate trigger a summary before the model sees them together.
    let can_compact_for_input = !state.history.annotated_items().is_empty()
        && !state.history.items_since_last_usage().any(|item| {
            matches!(item, ResponseItem::Message { role, .. } if role == "developer")
                || matches!(
                    item,
                    ResponseItem::FunctionCallOutput { call_id: None, name: Some(name), .. }
                        if name == "proposed_plan"
                )
        });
    let input_scope_limit = buffered_auto_compact_limit;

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
