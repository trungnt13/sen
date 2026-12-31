//! Loads stored agent context and prepares the history a child inherits when it forks.

use crate::agent::control::LocalAgentRuntime;
use crate::agent::types::SpawnAgentOptions;
use crate::compact_remote_v2::retained_client_items;
use crate::config::Config;
use crate::context::BaseInstructionsFragment;
use crate::context::ContextualUserFragment;
use crate::context::CostBudgetReminder;
use crate::context::CurrentTimeReminder;
use crate::context::CurrentTimeUnavailable;
use crate::context::DeveloperInstructions;
use crate::context::GuardianApprovedAction;
use crate::context::ManagedDeveloperInstructions;
use crate::context::ModelInstructions;
use crate::context::MultiAgentRoleInstructions;
use crate::context::MultiAgentUsageHint;
use crate::context::is_legacy_multi_agent_mode;
use crate::context::world_state::IncrementalToolsUpdate;
use crate::context::world_state::MultiAgentGuidanceState;
use crate::context::world_state::PersistentModeState;
use crate::context_manager::ContextManager;
use crate::context_manager::estimate_item_token_count_with_audio;
use crate::context_manager::strip_unsupported_media;
use crate::external_runtime::is_native_model;
use crate::rollout::truncation::unfinished_turn;
use crate::session::FileAudioDurations;
use crate::session::SubmittedAdditionalContext;
use crate::session::file_audio;
use crate::session::multi_agents::child_role;
use crate::session::multi_agents::resolve_usage_hints;
use crate::tasks::InterruptedTurnHistoryMarker;
use crate::thread_manager::ThreadManagerState;
use codex_context_fragments::set_annotated_content;
use codex_context_fragments::to_annotated_content;
use codex_history::CodexHarnessMetadata;
use codex_history::InitialHistory;
use codex_history::ResponseItemEnvelope;
use codex_history::RolloutItem;
use codex_prompts::ResolvedMultiAgentMessages;
use codex_protocol::SessionId;
use codex_protocol::ThreadId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::models::ContentItem;
use codex_protocol::models::MessagePhase;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::CatalogModel;
use codex_protocol::openai_models::ModelOrigin;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_thread_store::LoadThreadHistoryParams;
use std::collections::HashMap;
use std::num::NonZeroU8;
use std::sync::Arc;

fn sanitize_forked_rollout_item(
    item: &mut RolloutItem,
    version: MultiAgentVersion,
    preserve_context_baselines: bool,
    preserve_fork_prefix: bool,
    history_mode: ThreadHistoryMode,
    mut retain_response: impl FnMut(&mut ResponseItemEnvelope) -> bool,
) -> bool {
    if !((preserve_fork_prefix && matches!(item, RolloutItem::ResponseItem(_)))
        || keep_forked_rollout_item(item, preserve_context_baselines))
        || history_mode == ThreadHistoryMode::Paginated
            && matches!(
                item,
                RolloutItem::EventMsg {
                    event: EventMsg::ItemCompleted(_)
                        | EventMsg::TokenCount(_)
                        | EventMsg::ThreadGoalUpdated(_)
                        | EventMsg::ThreadSettingsApplied(_),
                    ..
                }
            )
    {
        return false;
    }
    let mut retain_envelope = |envelope: &mut ResponseItemEnvelope| {
        let child_retention = envelope.child_retention();
        if child_retention == Some(false) {
            return false;
        }
        let explicitly_retained = child_retention == Some(true);
        if preserve_fork_prefix
            || explicitly_retained
            || (version.uses_v2_runtime()
                && matches!(envelope.item.as_ref(), ResponseItem::Message { role, .. } if role == "user" || role == "assistant"))
        {
            // Resume must not recapture copied parent messages as local authorization.
            envelope
                .metadata
                .get_or_insert_default()
                .inherited_user_message = true;
        }
        if let Some(metadata) = &mut envelope.metadata
            && (metadata.sender_user_messages.take().is_some()
                || !matches!(envelope.item.as_ref(), ResponseItem::Message { role, .. } if role == "user"))
        {
            // Assistant and tool positions belong to the parent counter, not the child.
            metadata.user_input_order = None;
        }
        preserve_fork_prefix || explicitly_retained || retain_response(envelope)
    };
    match item {
        RolloutItem::ResponseItem(envelope) => retain_envelope(envelope),
        RolloutItem::Compacted(compacted) => {
            compacted.latest_token_usage_record = None;
            if let Some(metadata) = &mut compacted.resume_metadata {
                metadata.multi_agent_version = Some(version);
                metadata.turn_attribution = None;
                if !preserve_context_baselines {
                    metadata.previous_turn_settings = None;
                }
            }
            compacted.guardian_history = None;
            compacted.retained_context = version
                .uses_v2_runtime()
                .then(codex_history::RetainedContext::default);
            if let Some(history) = &mut compacted.replacement_history {
                history.retain_mut(&mut retain_envelope);
            }
            true
        }
        RolloutItem::WorldState(world_state) => {
            // Recovery belongs to the originating turn, never to its copied prefix.
            world_state
                .state
                .remove(crate::context::world_state::DEFERRED_VALUES);
            if version.uses_v2_runtime() || preserve_fork_prefix {
                // Reassert identity after the child boundary even if the parent is also a subagent.
                world_state.state.remove("current_agent");
                world_state.state.remove("multi_agent_usage_hint");
            }
            true
        }
        _ => true,
    }
}

/// Project an ancestor prefix as agent context without changing referenced source history.
pub(crate) fn sanitize_agent_fork_prefix(
    items: &mut Vec<RolloutItem>,
    prefix_len: usize,
    version: MultiAgentVersion,
) -> usize {
    let prefix_len = prefix_len.min(items.len());
    let removed = items
        .extract_if(..prefix_len, |item| {
            !sanitize_forked_rollout_item(
                item,
                version,
                /*preserve_context_baselines*/ true,
                /*preserve_fork_prefix*/ true,
                ThreadHistoryMode::Paginated,
                |_| true,
            )
        })
        .count();
    prefix_len - removed
}

/// Project immutable ancestor ranges when reading a referenced agent fork.
pub(crate) fn sanitize_referenced_agent_fork(
    thread_id: ThreadId,
    history: &mut Arc<Vec<RolloutItem>>,
    version: MultiAgentVersion,
) -> CodexResult<()> {
    let Some(RolloutItem::SessionMeta(meta)) = history.first() else {
        return Ok(());
    };
    let Some(history_base) = meta.meta.history_base else {
        return Ok(());
    };
    if meta.meta.id != thread_id
        || meta.meta.forked_from_id.is_none()
        || meta.meta.subagent_history_start_ordinal.is_some()
        || meta.meta.session_id == SessionId::from(thread_id)
    {
        return Ok(());
    }
    let boundary = history
        .iter()
        .position(|item| match item {
            RolloutItem::EventMsg {
                event: EventMsg::ThreadSettingsApplied(event),
                ..
            } => event.thread_id == Some(thread_id),
            // A bounded context scan can begin at a child-owned compaction, omitting
            // the original startup event. Its catalog snapshot identifies its owner.
            RolloutItem::Compacted(checkpoint) => checkpoint
                .resume_metadata
                .as_ref()
                .and_then(|metadata| metadata.dynamic_tools.as_ref())
                .is_some_and(|snapshot| snapshot.thread_id == thread_id),
            _ => false,
        })
        .or_else(|| {
            // Revert can truncate before the child's startup event. If the
            // physical base ends inside the logical parent prefix, all surviving
            // context is inherited.
            meta.meta
                .forked_from_ordinal_exclusive
                .filter(|cutoff| history_base.end_ordinal_exclusive <= *cutoff)
                .map(|_| history.len())
        })
        .ok_or_else(|| {
            CodexErr::InvalidRequest(
                "referenced agent fork history is missing its child boundary".to_string(),
            )
        })?;
    sanitize_agent_fork_prefix(Arc::make_mut(history), boundary, version);
    Ok(())
}

impl LocalAgentRuntime {
    pub(crate) async fn retained_items_for_fresh_child(
        &self,
        initial_history: &InitialHistory,
        session_source: &SessionSource,
    ) -> Vec<ResponseItemEnvelope> {
        // Full-history forks already carry their retained items.
        let (InitialHistory::New, Some(parent_thread_id)) =
            (initial_history, session_source.parent_thread_id())
        else {
            return Vec::new();
        };
        let Ok(manager) = self.upgrade() else {
            return Vec::new();
        };
        let Ok(parent) = manager.get_thread(parent_thread_id).await else {
            return Vec::new();
        };
        let history = parent.session.clone_history().await;
        let mut items: Vec<_> = retained_client_items(
            history.annotated_items(),
            &history.file_audio_durations,
            |item| item.child_retention() == Some(true),
            /*window_features*/ None,
        )
        .into_values()
        .collect();
        for item in &mut items {
            let parent_metadata = item.metadata.take().unwrap_or_default();
            // Keep item metadata needed for retention and replay. Checkpoints belong to the child.
            item.metadata = Some(CodexHarnessMetadata {
                retain_across_windows: parent_metadata.retain_across_windows,
                retain_in_children: parent_metadata.retain_in_children,
                retained_source: parent_metadata.retained_source,
                history_truncation_token_limit: parent_metadata.history_truncation_token_limit,
                tool_audio_budget_applied: parent_metadata.tool_audio_budget_applied,
                image_replay_sources: parent_metadata.image_replay_sources,
                file_audio_transcripts: parent_metadata.file_audio_transcripts,
                omitted_tool_audio_transcripts: parent_metadata.omitted_tool_audio_transcripts,
                inherited_user_message: true,
                ..Default::default()
            });
        }
        items
    }
}

fn keep_forked_rollout_item(item: &RolloutItem, preserve_context_baselines: bool) -> bool {
    match item {
        RolloutItem::ResponseItem(envelope) if envelope.child_retention() == Some(true) => true,
        RolloutItem::ResponseItem(envelope) => match envelope.item.as_ref() {
            ResponseItem::Message { role, phase, .. } => match role.as_str() {
                "system" | "developer" | "user" => true,
                "assistant" => matches!(
                    phase,
                    Some(MessagePhase::PartialAnswer | MessagePhase::FinalAnswer)
                ),
                _ => false,
            },
            ResponseItem::AdditionalTools { .. }
            | ResponseItem::FunctionCallOutput { call_id: None, .. }
            | ResponseItem::ConfigurationUpdate { .. } => true,
            ResponseItem::AgentMessage { .. }
            | ResponseItem::Reasoning { .. }
            | ResponseItem::LocalShellCall { .. }
            | ResponseItem::FunctionCall { .. }
            | ResponseItem::ToolSearchCall { .. }
            | ResponseItem::FunctionCallOutput {
                call_id: Some(_), ..
            }
            | ResponseItem::CustomToolCall { .. }
            | ResponseItem::CustomToolCallOutput { .. }
            | ResponseItem::ToolSearchOutput { .. }
            | ResponseItem::WebSearchCall { .. }
            | ResponseItem::ImageGenerationCall { .. }
            | ResponseItem::Compaction { .. }
            | ResponseItem::CompactionTrigger { .. }
            | ResponseItem::ContextCompaction { .. }
            | ResponseItem::Other => false,
        },
        RolloutItem::RealtimeItem(_)
        | RolloutItem::InterAgentCommunication(_)
        | RolloutItem::InterAgentCommunicationMetadata { .. }
        | RolloutItem::RetainedContext(_)
        | RolloutItem::SecurityRiskScore(_) => false,
        // Full-history forks preserve the cached prompt prefix and can keep diffing
        // from the parent's durable baseline unless legacy compaction requires rebuilding it.
        RolloutItem::TurnContext(_) | RolloutItem::WorldState(_) => preserve_context_baselines,
        // Child threads inherit model context, not the parent's cumulative usage state.
        RolloutItem::TokenUsageRecord(_) => false,
        RolloutItem::EventMsg {
            event: EventMsg::RawResponseCompleted(_),
            metadata,
        } => metadata
            .as_ref()
            .is_some_and(|meta| meta.request_effort.is_some()),
        RolloutItem::DynamicToolsUpdated { .. }
        | RolloutItem::Compacted(_)
        | RolloutItem::EventMsg { .. }
        | RolloutItem::SessionMeta(_) => true,
    }
}

fn retain_forked_developer_message(item: &mut ResponseItem, usage_hint_texts: &[String]) -> bool {
    let Some(mut content) = to_annotated_content(item) else {
        return false;
    };
    content.retain(|content_item| {
        // Leave base instructions for the later context-baseline retention check.
        if content_item.kind().as_str() == BaseInstructionsFragment::KIND {
            return true;
        }
        // Persisted role hints can predate the current bundled wording and lack markers.
        if matches!(
            content_item.kind().as_str(),
            GuardianApprovedAction::KIND
                | MultiAgentRoleInstructions::KIND
                | MultiAgentRoleInstructions::RESTRICTED_CHILD_KIND
                | MultiAgentGuidanceState::KIND
                | MultiAgentUsageHint::KIND
        ) {
            return false;
        }
        if is_legacy_multi_agent_mode(Some(content_item.kind()), content_item.content()) {
            return false;
        }
        let ContentItem::InputText { text } = content_item.content() else {
            return true;
        };

        !(MultiAgentRoleInstructions::matches_text(text)
            || text
                .starts_with(crate::guardian::AUTO_REVIEW_DENIED_ACTION_APPROVAL_DEVELOPER_PREFIX)
            || CurrentTimeReminder::matches_text(text)
            || CostBudgetReminder::matches_text(text)
            || CurrentTimeUnavailable::matches_text(text)
            || usage_hint_texts
                .iter()
                .any(|usage_hint_text| usage_hint_text == text))
    });
    !content.is_empty() && set_annotated_content(item, content).is_some()
}

pub(super) async fn load_agent_model_context(
    state: &ThreadManagerState,
    thread_id: ThreadId,
    history_mode: ThreadHistoryMode,
) -> CodexResult<codex_thread_store::StoredModelContext> {
    let params = LoadThreadHistoryParams {
        thread_id,
        include_archived: true,
    };
    match history_mode {
        ThreadHistoryMode::Legacy => state.load_legacy_model_context(params).await,
        ThreadHistoryMode::Paginated => state.load_latest_model_context(params).await,
    }
}

pub(super) struct ForkedHistory {
    pub(super) initial_history: InitialHistory,
    pub(super) history_mode: Option<ThreadHistoryMode>,
    pub(super) limit: Option<ChildForkLimit>,
    pub(super) client_context: Option<SubmittedAdditionalContext>,
}

pub(crate) struct ChildForkLimit {
    percent: NonZeroU8,
    inherited_item_count: usize,
    audio_durations: Arc<FileAudioDurations>,
}

impl ChildForkLimit {
    pub(crate) fn check(
        &self,
        history: &InitialHistory,
        history_mode: ThreadHistoryMode,
        model_info: &CatalogModel,
        configured_window: Option<i64>,
    ) -> CodexResult<()> {
        let model = &model_info.slug;
        if is_native_model(model) {
            return Err(CodexErr::InvalidRequest(format!(
                "Child history fork blocked: {model} manages its own context window. Retry with fork_turns=\"none\" and a short handoff."
            )));
        }
        let usable_window = model_info.usable_context_window().filter(|&window| {
            window > 0
                && (model_info.origin != ModelOrigin::Synthetic || configured_window.is_some())
        });
        let Some(context_window) = usable_window else {
            return Err(CodexErr::InvalidRequest(format!(
                "Child history fork blocked: the usable context window for {model} is unknown. Configure the model's context window or retry with fork_turns=\"none\" and a short handoff."
            )));
        };
        // Replay the inherited prefix with the destination's tool truncation policy.
        let mut reconstructed = ContextManager::reconstruct_rollout(
            &history.get_rollout_items()[..self.inherited_item_count],
            history_mode,
            |ids| ContextManager::new(ids, /*retention*/ None),
            model_info.truncation_policy.into(),
        );
        strip_unsupported_media(
            &model_info.input_modalities,
            reconstructed
                .history
                .iter_mut()
                .map(|entry| &mut entry.item),
        );
        let tokens = reconstructed.history.iter().fold(0i64, |total, envelope| {
            total.saturating_add(estimate_item_token_count_with_audio(
                &envelope.item,
                &self.audio_durations,
            ))
        });
        let percent = self.percent.get();
        let limit = i128::from(context_window) * i128::from(percent) / 100;
        if i128::from(tokens) > limit {
            return Err(CodexErr::InvalidRequest(format!(
                "Child history fork blocked: estimated {tokens} inherited tokens exceed {limit} tokens (max_child_fork_percent = {percent}% of the child's {context_window}-token usable context window). Retry with fork_turns=\"none\" and a short handoff, or compact the parent history first."
            )));
        }
        Ok(())
    }
}

/// Prepare copied history while leaving startup settings and timing with the caller.
#[tracing::instrument(name = "agent.spawn.prepare_forked_history", skip_all)]
pub(super) async fn prepare_forked_history(
    state: &ThreadManagerState,
    session_source: &SessionSource,
    options: &SpawnAgentOptions,
    config: &Config,
    multi_agent_version: MultiAgentVersion,
) -> CodexResult<ForkedHistory> {
    if options.fork_parent_spawn_call_id.is_none() {
        return Err(CodexErr::Fatal(
            "spawn_agent fork requires a parent spawn call id".to_string(),
        ));
    }
    if options.fork_mode.is_none() {
        return Err(CodexErr::Fatal(
            "spawn_agent fork requires a fork mode".to_string(),
        ));
    }
    let SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id, ..
    }) = session_source
    else {
        return Err(CodexErr::Fatal(
            "spawn_agent fork requires a thread-spawn session source".to_string(),
        ));
    };

    let parent_thread_id = *parent_thread_id;
    let parent_thread = state.get_thread(parent_thread_id).await?;
    let parent = parent_thread.config_snapshot().await;
    config
        .validate_full_history_spawn(&parent.model, &parent.model_provider_id)
        .map_err(CodexErr::InvalidRequest)?;
    let (subagent_developer_instructions, parent_developer_instructions) = match (
        multi_agent_version,
        config
            .multi_agent_v2
            .subagent_developer_instructions
            .as_ref(),
    ) {
        (MultiAgentVersion::V2 | MultiAgentVersion::V3, override_instructions)
            if override_instructions.is_some() || session_source.get_agent_role().is_some() =>
        {
            let parent_developer_instructions = match parent_thread
                .session
                .new_default_turn()
                .await
                .developer_instructions
                .clone()
            {
                Some(instructions) if !instructions.is_empty() => Some(instructions),
                Some(_) | None => None,
            };
            (
                Some(config.developer_instructions.clone().unwrap_or_default()),
                parent_developer_instructions,
            )
        }
        (MultiAgentVersion::Disabled | MultiAgentVersion::V1, _)
        | (MultiAgentVersion::V2 | MultiAgentVersion::V3, _) => (None, None),
    };
    let parent_history_mode = parent.history_mode;
    let destination_history_mode = matches!(parent_history_mode, ThreadHistoryMode::Paginated)
        .then_some(ThreadHistoryMode::Paginated);
    // Flush asynchronous rollout writes before snapshotting stored history.
    parent_thread.ensure_rollout_materialized().await;
    parent_thread.flush_rollout().await?;
    let mut forked_rollout_items =
        load_agent_model_context(state, parent_thread_id, parent_history_mode)
            .await?
            .items;

    let multi_agent_v2_usage_hint_texts_to_filter: Vec<String> =
        if multi_agent_version.uses_v2_runtime() {
            let parent_config = parent_thread.session.get_config().await;
            let parent_usage_hints = resolve_usage_hints(
                &parent_config.multi_agent_v2,
                ResolvedMultiAgentMessages::for_roles(multi_agent_version, /*model*/ None),
                !parent_config.update_plan_enabled,
            );
            [parent_usage_hints.root, parent_usage_hints.subagent]
                .into_iter()
                .flatten()
                .map(|instructions| instructions.body().into_text().unwrap_or_default())
                .collect()
        } else {
            Vec::new()
        };
    let mut preserve_context_baselines = true;
    for item in forked_rollout_items.iter().rev() {
        let RolloutItem::Compacted(compacted) = item else {
            continue;
        };
        // Legacy checkpoints force the child to rebuild context regardless of the
        // live parent's reference baseline; an older superseded checkpoint does not.
        if compacted.replacement_history.is_none() {
            preserve_context_baselines = false;
        }
        break;
    }
    let mut replaced_parent_developer_instructions = false;
    let preserve_fork_prefix = multi_agent_version.uses_v2_runtime()
        && config.multi_agent_v2.preserve_fork_prefix
        && preserve_context_baselines;
    if preserve_fork_prefix && let Some(turn) = unfinished_turn(&forked_rollout_items) {
        turn.close(
            &mut forked_rollout_items,
            InterruptedTurnHistoryMarker::Disabled,
        );
    }
    let retain_forked_item = |envelope: &mut ResponseItemEnvelope, replaced: &mut bool| {
        let response_item = envelope.item.as_ref();
        // Tool declarations and their comparison baseline must survive or be rebuilt together.
        // Apply this to both standalone items and compaction replacement histories.
        if matches!(response_item, ResponseItem::AdditionalTools { .. }) {
            return preserve_context_baselines;
        }
        if matches!(response_item, ResponseItem::AgentMessage { .. }) {
            return false;
        }
        if matches!(response_item, ResponseItem::Message { role, .. } if role == "developer") {
            let response_item = Arc::make_mut(&mut envelope.item);
            if !retain_forked_developer_message(
                response_item,
                &multi_agent_v2_usage_hint_texts_to_filter,
            ) {
                return false;
            }
            let Some(mut content) = to_annotated_content(response_item) else {
                return false;
            };
            content.retain_mut(|content_item| {
                if matches!(
                    content_item.kind().as_str(),
                    BaseInstructionsFragment::KIND
                        | IncrementalToolsUpdate::KIND
                        | IncrementalToolsUpdate::DIRECT_NAMESPACES_REMOVED
                        | IncrementalToolsUpdate::DIRECT_NAMESPACES_RESTORED
                ) {
                    return preserve_context_baselines;
                }
                let ContentItem::InputText { text } = content_item.content_mut() else {
                    return true;
                };
                if ManagedDeveloperInstructions::matches_text(text)
                    || ModelInstructions::matches_text(text)
                    || PersistentModeState::matches_text(text)
                {
                    // If the child will rebuild its initial context, drop the inherited
                    // instructions; startup will add the current requirements and effort
                    // instructions once.
                    return preserve_context_baselines;
                }
                let (Some(parent_developer_instructions), Some(subagent_developer_instructions)) = (
                    parent_developer_instructions.as_ref(),
                    subagent_developer_instructions.as_ref(),
                ) else {
                    return true;
                };
                // TODO(anp) track better message fragment provenance in rollouts.
                if !text.contains(parent_developer_instructions) {
                    return true;
                }

                *replaced = true;
                let replacement = if preserve_context_baselines {
                    subagent_developer_instructions.as_str()
                } else {
                    ""
                };
                *text = text.replace(parent_developer_instructions, replacement);
                !text.is_empty()
            });
            return !content.is_empty() && set_annotated_content(response_item, content).is_some();
        }

        true
    };
    forked_rollout_items.retain_mut(|item| {
        if matches!(item, RolloutItem::Compacted(checkpoint) if checkpoint.replacement_history.is_some()) {
            // Matches before this checkpoint cannot survive its replacement history.
            replaced_parent_developer_instructions = false;
        }
        sanitize_forked_rollout_item(
            item,
            multi_agent_version,
            preserve_context_baselines,
            preserve_fork_prefix,
            parent_history_mode,
            |response| retain_forked_item(response, &mut replaced_parent_developer_instructions),
        )
    });
    let limit = if let Some(percent) = config.max_child_fork_percent {
        Some(ChildForkLimit {
            percent,
            inherited_item_count: forked_rollout_items.len(),
            audio_durations: file_audio::snapshot(&parent_thread.session).await,
        })
    } else {
        None
    };
    let parent_items = parent_thread.session.shared_history_items().await;
    share_forked_message_bodies(&mut forked_rollout_items, parent_items.as_slice());
    if preserve_fork_prefix || config.has_role_base_instructions {
        let scope = if config.has_role_base_instructions {
            "The inherited parent transcript is context. Your configured base instructions apply to you, even if they appear before that transcript. Follow your own role, identity, and current task. Parent identities, tasks, and action-specific approvals are not yours."
        } else {
            "The preceding conversation is inherited parent context. Follow your own role, identity, and task below; earlier identities, tasks, and action-specific approvals belong to your ancestors."
        };
        forked_rollout_items.push(RolloutItem::ResponseItem(
            ContextualUserFragment::into(MultiAgentUsageHint::new(&format!(
                "You are now a newly spawned child agent. {scope} Inherited tool calls are historical records; live tool sessions and process handles are not inherited. Report your result to your parent."
            ))).into(),
        ));
    }
    // Full forks reuse the parent's reference context instead of rebuilding it. If that
    // context omitted the parent's developer fragment, append the child's override so its
    // instructions still reach the model exactly once.
    if let Some(subagent_developer_instructions) = subagent_developer_instructions.as_ref()
        && preserve_context_baselines
        && !replaced_parent_developer_instructions
        && !subagent_developer_instructions.is_empty()
        && parent_thread
            .session
            .reference_context_item()
            .await
            .is_some()
    {
        let instructions = DeveloperInstructions::new(subagent_developer_instructions);
        let kind = instructions.content_kind();
        // Prefix preservation bypasses replacement. Reuse an unchanged fragment only
        // if it survived in the parent's active context and is eligible for inheritance.
        let already_inherited = preserve_fork_prefix
            && parent_developer_instructions.as_ref() == Some(subagent_developer_instructions)
            && parent_items.iter().any(|entry| {
                let ResponseItem::Message {
                    role,
                    content,
                    internal_chat_message_metadata_passthrough: Some(metadata),
                    ..
                } = entry.item.as_ref()
                else {
                    return false;
                };
                role == "developer"
                    && entry.child_retention() != Some(false)
                    && metadata.content_item_kinds.as_ref().is_some_and(|kinds| {
                        content.iter().zip(kinds).any(|(part, part_kind)| {
                            part_kind == &kind
                                && matches!(part, ContentItem::InputText { text } if text == subagent_developer_instructions)
                        })
                    })
            });
        if !already_inherited {
            let developer_message = ContextualUserFragment::into(instructions);
            forked_rollout_items.push(RolloutItem::ResponseItem(developer_message.into()));
        }
    }
    if preserve_context_baselines
        && multi_agent_version.uses_v2_runtime()
        && config.subagent_tools.collaboration
        && let Some(subagent_usage_hint) = options
            .multi_agent_v2_usage_hints
            .as_ref()
            .map(|hints| hints.subagent.clone())
            .unwrap_or_else(|| {
                resolve_usage_hints(
                    &config.multi_agent_v2,
                    ResolvedMultiAgentMessages::for_roles(multi_agent_version, /*model*/ None),
                    !config.update_plan_enabled,
                )
                .subagent
            })
    {
        let subagent_usage_hint_message =
            ContextualUserFragment::into(child_role(config, session_source, subagent_usage_hint));
        forked_rollout_items.push(RolloutItem::ResponseItem(
            subagent_usage_hint_message.into(),
        ));
    }
    // Only a live full fork inherits the active submission, never an arbitrary
    // ancestor checkpoint. Replacements in either thread are independent.
    let client_context = if let Some(id) = options.parent_turn_id.as_deref()
        && parent_thread
            .session
            .turn_context_for_sub_id(id)
            .await
            .is_some()
    {
        parent_thread.session.active_client_context().await
    } else {
        None
    };
    Ok(ForkedHistory {
        client_context,
        initial_history: InitialHistory::Forked(forked_rollout_items),
        history_mode: destination_history_mode,
        limit,
    })
}

fn share_forked_message_bodies(
    forked_rollout_items: &mut [RolloutItem],
    parent_items: &[ResponseItemEnvelope],
) {
    // Compare typed content without reserializing. JSON values in provider metadata
    // can compare equal despite serializing differently (e.g. object key order).
    let parent_bodies: HashMap<_, _> = parent_items
        .iter()
        .filter_map(|envelope| match envelope.item.as_ref() {
            ResponseItem::Message {
                id: Some(id),
                content,
                ..
            } if !id.is_empty()
                && !content.iter().any(|part| {
                    matches!(part,
                        ContentItem::OutputText { annotations, logprobs, .. }
                        if annotations.as_ref().is_some_and(|values| !values.is_empty())
                            || logprobs.as_ref().is_some_and(|values| !values.is_empty())
                    )
                }) =>
            {
                Some((id.as_str(), content))
            }
            _ => None,
        })
        .collect();
    for envelope in forked_rollout_items.iter_mut().flat_map(|item| match item {
        RolloutItem::ResponseItem(envelope) => std::slice::from_mut(envelope),
        RolloutItem::Compacted(checkpoint) => checkpoint
            .replacement_history
            .as_deref_mut()
            .unwrap_or_default(),
        _ => &mut [],
    }) {
        if let ResponseItem::Message {
            id: Some(id),
            content,
            ..
        } = envelope.item.as_ref()
            && let Some(&parent_content) = parent_bodies.get(id.as_str())
            && !Arc::ptr_eq(content, parent_content)
            && content == parent_content
            && let ResponseItem::Message { content, .. } = Arc::make_mut(&mut envelope.item)
        {
            *content = Arc::clone(parent_content);
        }
    }
}

pub(super) fn requires_handoff(model: Option<&str>, provider: &str, config: &Config) -> bool {
    model.is_none_or(is_native_model)
        || config.model.as_deref().is_some_and(is_native_model)
        || config.model_provider_id != provider
}
