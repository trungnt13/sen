//! Handles reply-bearing turn-input operations.
//!
//! This is the one place Core decides whether submitted input starts a turn,
//! steers an active turn, or is rejected. It replies after that decision; it
//! does not wait for updates to the in-memory model context,
//! rollout persistence, or sampling.
//!
//! Persistent thread settings apply on Started and Steered. Turn start
//! options only update turn context on Started; input provenance follows each request.
//! Host shutdown admission is checked before reserving or starting a new turn.
//! Parent-delegated input and native child results finish admitted work during drain.
//! Other automatic starts remain gated.
//! Realtime drain refusals are returned to the fanout for ordered session teardown.

use super::TurnInput;
use super::UserInputMetadata;
use super::context_window::TaskMail;
use super::input_queue::InputQueueEntry;
use super::input_queue::SubmittedAdditionalContext;
use super::session::Session;
use super::session::SessionConfiguration;
use super::session::SessionSettingsUpdate;
use super::thread_settings;
use super::turn_context::NewTurnContextOptions;
use super::turn_context::TurnContext;
use crate::WithTurnExtensionData;
use crate::agent::helper_daybreak::goal::GoalDaybreakAdmission;
use crate::agent::helper_daybreak::turn::DaybreakTurnAdmission;
use crate::agent::helper_daybreak::turn::SavedProgramResolution;
use crate::context::ContextualUserFragment;
use crate::context::InternalContextSource;
use crate::context::InternalModelContextFragment;
use crate::context::world_state::AdditionalContextState;
use crate::realtime_history::RealtimeHistoryState;
use crate::state::ActiveTurn;
use crate::state::RunningTask;
use crate::state::TurnState;
use crate::tasks::RegularTask;
use codex_extension_api::NativeRealtimeOrigin;
use codex_features::Feature;
use codex_history::CodexHarnessMetadata;
use codex_history::ResponseItemEnvelope;
use codex_history::UserInputOrigin;
use codex_protocol::config_types::ModeKind;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::NativeRuntime;
use codex_protocol::protocol::AdditionalContextEntry;
use codex_protocol::protocol::AdditionalContextKind;
use codex_protocol::protocol::NonSteerableTurnKind;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::turn_input::AnnotatedResponseItem;
use codex_protocol::turn_input::NotSubmittedReason;
use codex_protocol::turn_input::ResponsesApiClientMetadataUpdate;
type SubmittedTurnInput = codex_protocol::turn_input::TurnInput<ResolvedUserInput>;
use codex_protocol::turn_input::TurnInputMode;
type TurnInputRequest = codex_protocol::turn_input::TurnInputRequest<ResolvedUserInput>;
use codex_protocol::turn_input::TurnInputSubmission;
use codex_protocol::turn_input::TurnStartOptions;
use codex_user_input::ResolvedUserInput;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Weak;

pub(super) struct ResumedTask(pub(super) Option<String>);

#[path = "turn_input_agent.rs"]
mod agent;

#[cfg(test)]
#[path = "turn_input_tests.rs"]
mod tests;

/// Keeps automatic wake admission alive until the reserved turn is registered.
pub(crate) struct PendingWorkTurnReservation {
    pub(crate) turn_state: Arc<tokio::sync::Mutex<TurnState>>,
    pub(crate) previous_options: TurnStartOptions,
    pub(crate) admission: Option<Box<dyn Send>>,
    pub(crate) mailbox_wake: bool,
}

/// Why input is starting a turn; shared by admission and input delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnStartKind {
    User,
    Automatic,
    Recovery,
}

impl TurnStartKind {
    fn permits_mode(self, mode: ModeKind) -> bool {
        match self {
            Self::User | Self::Recovery => true,
            Self::Automatic => mode != ModeKind::Plan,
        }
    }

    /// Automatic work may neither leave an existing Plan mode nor enter it.
    fn permits_settings(
        self,
        current: &SessionConfiguration,
        proposed: &SessionConfiguration,
    ) -> bool {
        self.permits_mode(current.step_settings.collaboration_mode.mode)
            && self.permits_mode(proposed.step_settings.collaboration_mode.mode)
    }
}

/// Thread settings and start-only options prepared before Core knows whether
/// turn input starts or steers.
///
/// Thread settings are validated up front but only applied after Core accepts
/// the input. Start-only options are only consumed by `apply_started`.
struct PreparedTurnInputSettings {
    thread_settings_update: Option<SessionSettingsUpdate>,
    start_options: TurnStartOptions,
    goal_daybreak: Option<Arc<GoalDaybreakAdmission>>,
    queued_daybreak: Option<Arc<DaybreakTurnAdmission>>,
}

impl PreparedTurnInputSettings {
    /// Validates turn-input settings without applying them so rejected input
    /// leaves the thread unchanged.
    async fn prepare(
        session: &Session,
        thread_settings: impl Into<WithTurnExtensionData<ThreadSettingsOverrides>>,
        start_options: TurnStartOptions,
    ) -> CodexResult<Self> {
        let thread_settings = thread_settings.into();
        let thread_settings_update = if thread_settings.request
            == ThreadSettingsOverrides::default()
            && thread_settings.turn_extension_init.is_none()
        {
            None
        } else {
            let updates = thread_settings::prepare_update(
                thread_settings,
                &session.services.selected_capability_roots,
            );
            session
                .preview_settings(&updates)
                .await
                .map_err(|error| CodexErr::InvalidRequest(error.to_string()))?;
            Some(updates)
        };
        Ok(Self {
            thread_settings_update,
            start_options,
            goal_daybreak: None,
            queued_daybreak: None,
        })
    }

    /// Applies persistent settings and start-only options before creating a
    /// new turn context. Returns `None` if admission rejects the candidate,
    /// without committing its settings.
    async fn apply_started(
        self,
        session: &Arc<Session>,
        submission_id: String,
        kind: TurnStartKind,
    ) -> CodexResult<Option<Arc<TurnContext>>> {
        let TurnStartOptions {
            client_turn_id,
            inferred_workspace_kind,
            turn_trigger,
            final_output_json_schema,
            direct_only_tool_namespaces,
            service_tier,
            prompt_cache_ttl,
            parent_turn_id,
            initiating_agent_path,
            root_turn_id,
            cyber_access_program,
            inherited_client_metadata,
        } = self.start_options;
        // Child turns may inherit the queue trigger, but never the queue attachment.
        let queued_input = self.queued_daybreak.is_some();
        let daybreak_admission = if kind == TurnStartKind::User && !queued_input {
            DaybreakTurnAdmission::for_helper(session).map(Arc::new)
        } else {
            self.queued_daybreak
        };
        let emit_thread_settings_applied = self.thread_settings_update.is_some();
        let _settings_guard = if emit_thread_settings_applied {
            Some(thread_settings::acquire_persistence_lock(session).await)
        } else {
            None
        };
        let mut updates = self.thread_settings_update.unwrap_or_default();
        updates.service_tier_for_turn = service_tier;

        let options = NewTurnContextOptions {
            client_turn_id,
            direct_only_tool_namespaces,
            final_output_json_schema,
            prompt_cache_ttl,
            cyber_access_program,
            daybreak_admission,
            goal_daybreak: self.goal_daybreak.map(|admission| admission.0.clone()),
        };
        let turn_context = match kind {
            TurnStartKind::User | TurnStartKind::Recovery => Some(
                session
                    .new_turn_with_sub_id(submission_id.clone(), updates, options)
                    .await?,
            ),
            TurnStartKind::Automatic => {
                session
                    .new_turn_with_sub_id_if(
                        submission_id.clone(),
                        updates,
                        options,
                        |current, proposed| kind.permits_settings(current, proposed),
                    )
                    .await?
            }
        };
        let Some((turn_context, settings_snapshot)) = turn_context else {
            return Ok(None);
        };
        // Both queue dispatchers remove the item on Started. Reject it before
        // recording any input so the user can retry it with a compatible model.
        if queued_input
            && let Some(saved) = turn_context.extension_data.get::<SavedProgramResolution>()
        {
            saved.validate()?;
        }
        if kind == TurnStartKind::Recovery {
            // Recovered prompts are already in model history, but their live provenance
            // cannot be renewed. A later steer must not reinterpret the recovered input.
            super::InputOrigin::UNKNOWN.record(&turn_context);
        }
        turn_context
            .turn_metadata_state
            .update_responsesapi_client_metadata(ResponsesApiClientMetadataUpdate {
                replacement: Some(inherited_client_metadata),
                ..Default::default()
            });
        if let Some(kind) = inferred_workspace_kind {
            turn_context
                .turn_metadata_state
                .set_inferred_workspace_kind(kind);
        }
        if let Some(turn_trigger) = turn_trigger {
            turn_context
                .turn_metadata_state
                .set_turn_trigger(turn_trigger);
        }
        if emit_thread_settings_applied {
            thread_settings::emit_applied(session, submission_id, settings_snapshot).await;
        }
        if let Some(parent_turn_id) = parent_turn_id {
            if let Some(initiating_agent_path) = initiating_agent_path {
                turn_context
                    .turn_metadata_state
                    .set_initiating_agent_path(initiating_agent_path);
            }
            turn_context
                .turn_metadata_state
                .set_parent_turn_id(parent_turn_id);
        }
        if let Some(root_turn_id) = root_turn_id {
            turn_context
                .turn_metadata_state
                .set_root_turn_id(root_turn_id);
        }
        Ok(Some(turn_context))
    }

    /// Applies only persistent settings after steering succeeds. The active
    /// turn keeps its existing context; subsequent turns see the update.
    async fn apply_steered(self, session: &Session, submission_id: String) -> CodexResult<()> {
        let Some(thread_settings_update) = self.thread_settings_update else {
            return Ok(());
        };
        thread_settings::apply_update(session, submission_id, thread_settings_update)
            .await
            .map_err(|error| CodexErr::InvalidRequest(error.to_string()))
    }
}

#[cfg(test)]
pub(super) async fn handle(
    session: &Arc<Session>,
    request: impl Into<WithTurnExtensionData<TurnInputRequest>>,
    mode: TurnInputMode,
    submission_id: String,
) -> CodexResult<TurnInputSubmission> {
    admit(
        session,
        &tracing::Span::none(),
        request.into(),
        mode,
        submission_id,
        /*realtime_admission*/ None,
    )
    .await
}

#[derive(Clone, Copy)]
pub(super) struct RealtimeAdmission<'a> {
    pub(super) handoff_id: Option<uuid::Uuid>,
    pub(super) media_call_id: Option<&'a str>,
}

#[tracing::instrument(
    name = "codex.turn_input",
    level = "trace",
    skip_all,
    fields(conversation.id = %session.thread_id, turn.id)
)]
pub(super) async fn admit(
    session: &Arc<Session>,
    dispatch_span: &tracing::Span,
    mut request: WithTurnExtensionData<TurnInputRequest>,
    mode: TurnInputMode,
    submission_id: String,
    realtime_admission: Option<RealtimeAdmission<'_>>,
) -> CodexResult<TurnInputSubmission> {
    session.conversation.check_history_recovery()?;
    let goal_daybreak = request
        .turn_extension_init
        .as_mut()
        .and_then(codex_extension_api::ExtensionDataInit::remove::<GoalDaybreakAdmission>);
    if goal_daybreak.is_some() {
        // Only Core's goal-specific idle entry point can supply this attachment.
        // It supplies no other data, so consuming it must not clear host defaults.
        request.turn_extension_init = None;
    }
    if request.request.start.service_tier.is_some()
        && let Some(reason) = crate::agent::host::service_tier_override_rejection(session)
    {
        return Err(CodexErr::InvalidRequest(reason.into()));
    }
    if let SubmittedTurnInput::ResponseItem(item)
    | SubmittedTurnInput::AnnotatedResponseItem(AnnotatedResponseItem { item, .. }) =
        &request.request.input
    {
        session.validate_injected_response_item(item)?;
    }
    // Native agent follow-ups do not use the request's additional context.
    if !(matches!(mode, TurnInputMode::StartOrSteer)
        && matches!(
            request.request.input,
            SubmittedTurnInput::InterAgentCommunication(_)
        ))
    {
        request
            .request
            .additional_context
            .iter()
            .flat_map(BTreeMap::values)
            .try_for_each(AdditionalContextEntry::validate)
            .map_err(|message| CodexErr::InvalidRequest(message.to_owned()))?;
    }
    let result = match mode {
        TurnInputMode::StartOrSteer => {
            start_or_steer(
                session,
                dispatch_span,
                request,
                /*expected_turn_id*/ None,
                submission_id,
                realtime_admission,
            )
            .await
        }
        TurnInputMode::StartIfIdle => {
            let kind = match &request.request.input {
                SubmittedTurnInput::UserInput { content, .. } if !content.is_empty() => {
                    TurnStartKind::User
                }
                SubmittedTurnInput::UserInput { .. }
                | SubmittedTurnInput::ResponseItem(_)
                | SubmittedTurnInput::AnnotatedResponseItem(_)
                | SubmittedTurnInput::InterAgentCommunication(_) => TurnStartKind::Automatic,
            };
            start_if_idle(
                session,
                request,
                submission_id,
                kind,
                /*expected_previous_turn_id*/ None,
                realtime_admission,
                goal_daybreak.filter(|_| kind == TurnStartKind::Automatic),
            )
            .await
        }
        TurnInputMode::ContinueIfIdle {
            expected_previous_turn_id,
        } => {
            let mut request = request;
            match &request.request.input {
                SubmittedTurnInput::ResponseItem(_)
                | SubmittedTurnInput::AnnotatedResponseItem(_) => {
                    request.request.start.client_turn_id = None;
                }
                SubmittedTurnInput::UserInput { content, .. } if content.is_empty() => {
                    request.request.start = session.agent_message_wake_options().await;
                }
                SubmittedTurnInput::UserInput { .. }
                | SubmittedTurnInput::InterAgentCommunication(_) => {
                    return Err(CodexErr::InvalidRequest(
                        "continuation requires internal response input or an empty wake"
                            .to_string(),
                    ));
                }
            }
            start_if_idle(
                session,
                request,
                submission_id,
                TurnStartKind::Recovery,
                Some(expected_previous_turn_id),
                realtime_admission,
                /*goal_daybreak*/ None,
            )
            .await
        }
        TurnInputMode::Steer { expected_turn_id } => {
            start_or_steer(
                session,
                dispatch_span,
                request,
                Some(expected_turn_id),
                submission_id,
                realtime_admission,
            )
            .await
        }
    };
    // Record the turn ID on the input span, including when it starts a new turn.
    if let Ok(
        TurnInputSubmission::Started { turn_id, .. } | TurnInputSubmission::Steered { turn_id, .. },
    ) = &result
    {
        tracing::Span::current().record("turn.id", turn_id);
    }
    result
}

#[tracing::instrument(
    name = "codex.turn_input",
    level = "trace",
    skip_all,
    fields(conversation.id = %session.thread_id, turn.id)
)]
pub(super) async fn handle_recovery(
    session: &Arc<Session>,
    thread_settings: impl Into<WithTurnExtensionData<ThreadSettingsOverrides>>,
    start_options: TurnStartOptions,
    submission_id: String,
) -> CodexResult<TurnInputSubmission> {
    session.conversation.check_history_recovery()?;
    let WithTurnExtensionData {
        request: thread_settings,
        turn_extension_init,
    } = thread_settings.into();
    let request = TurnInputRequest::user_input(Vec::new())
        .with_thread_settings(thread_settings)
        .on_start(start_options);
    let result = start_if_idle(
        session,
        WithTurnExtensionData {
            request,
            turn_extension_init,
        },
        submission_id,
        TurnStartKind::Recovery,
        /*expected_previous_turn_id*/ None,
        /*realtime_admission*/ None,
        /*goal_daybreak*/ None,
    )
    .await;
    if let Ok(TurnInputSubmission::Started { turn_id, .. }) = &result {
        tracing::Span::current().record("turn.id", turn_id);
    }
    result
}

fn take_input_metadata(
    ids: &codex_thread_context_ids::ThreadContextIds,
    request: &mut TurnInputRequest,
    realtime_admission: Option<RealtimeAdmission<'_>>,
) -> UserInputMetadata {
    const DICTATION_KEY: &str = "codex_app_used_dictation";
    // Capture provenance on this input before applying mutable turn metadata.
    let metadata = &mut request.responsesapi_client_metadata;
    let replacement = metadata
        .replacement
        .as_mut()
        .and_then(|map| map.remove(DICTATION_KEY));
    let patch = metadata
        .patch
        .as_mut()
        .and_then(|map| map.remove(DICTATION_KEY));
    let native_realtime_origin = match realtime_admission {
        Some(admission) => super::input_origin::voice_origin(admission.media_call_id),
        None if request.start.turn_trigger.as_deref() == Some("realtime") => {
            NativeRealtimeOrigin::Ambiguous
        }
        None => NativeRealtimeOrigin::Typed,
    };
    let realtime_handoff_id = realtime_admission.and_then(|admission| admission.handoff_id);
    let user_item_uuid = match &request.input {
        SubmittedTurnInput::UserInput { content, .. } if !content.is_empty() => {
            Some(realtime_handoff_id.unwrap_or_else(|| ids.next_turn_item_id()))
        }
        _ => None,
    };
    UserInputMetadata {
        native_realtime_origin,
        used_dictation: patch.or(replacement).and_then(|value| value.parse().ok()),
        origin: UserInputOrigin::from_turn_trigger(request.start.turn_trigger.as_deref()),
        user_item_uuid,
        realtime_handoff_id,
        extension_data: std::mem::take(&mut request.user_input_extension_data),
        ..Default::default()
    }
}

/// Keep the input with its settings and metadata until we decide where to send it.
struct TurnOffer {
    settings: PreparedTurnInputSettings,
    input: SubmittedTurnInput,
    metadata: UserInputMetadata,
    additional_context: Option<SubmittedAdditionalContext>,
    client: ResponsesApiClientMetadataUpdate,
}

impl TurnOffer {
    async fn prepare(
        session: &Session,
        request: WithTurnExtensionData<TurnInputRequest>,
        realtime: Option<RealtimeAdmission<'_>>,
    ) -> CodexResult<Self> {
        let WithTurnExtensionData {
            mut request,
            turn_extension_init,
        } = request;
        let metadata = take_input_metadata(&session.context_ids, &mut request, realtime);
        let settings = PreparedTurnInputSettings::prepare(
            session,
            WithTurnExtensionData {
                request: request.thread_settings,
                turn_extension_init,
            },
            request.start,
        )
        .await?;
        Ok(Self {
            settings,
            input: request.input,
            metadata,
            additional_context: request
                .additional_context
                .map(SubmittedAdditionalContext::from),
            client: request.responsesapi_client_metadata,
        })
    }

    fn check_steer(
        &self,
        active_task: &RunningTask,
        expected_turn_id: Option<&str>,
    ) -> Result<(), NotSubmittedReason> {
        let active_turn_id = &active_task.turn_context.sub_id;

        if let Some(expected_turn_id) = expected_turn_id
            && expected_turn_id != active_turn_id
        {
            return Err(NotSubmittedReason::ExpectedTurnMismatch {
                expected: expected_turn_id.to_string(),
                actual: active_turn_id.clone(),
            });
        }

        match active_task.kind {
            crate::state::TaskKind::Regular => {}
            crate::state::TaskKind::Review => {
                return Err(NotSubmittedReason::ActiveTurnNotSteerable {
                    turn_kind: NonSteerableTurnKind::Review,
                });
            }
            crate::state::TaskKind::Compact => {
                return Err(NotSubmittedReason::ActiveTurnNotSteerable {
                    turn_kind: NonSteerableTurnKind::Compact,
                });
            }
        }

        if matches!(&self.input, SubmittedTurnInput::UserInput { content, .. } if content.is_empty())
        {
            return Err(NotSubmittedReason::EmptyInput);
        }
        // Compare JSON values directly instead of serialized schema text.
        // Value equality ignores object key order while preserving array and
        // scalar distinctions; broader JSON Schema equivalence is out of scope.
        if let Some(required_schema) = &self.settings.start_options.final_output_json_schema
            && active_task.turn_context.final_output_json_schema.as_ref() != Some(required_schema)
        {
            return Err(NotSubmittedReason::ActiveTurnOutputSchemaMismatch);
        }
        Ok(())
    }

    async fn start(
        self,
        session: &Arc<Session>,
        submission_id: String,
    ) -> CodexResult<TurnInputSubmission> {
        // MAv1 sends explicit input to spawned agents as part of an existing
        // parent's work. Client RPCs are gated separately by the host.
        let is_delegated_input = self.settings.start_options.parent_turn_id.is_some()
            && matches!(
                session
                    .state
                    .lock()
                    .await
                    .session_configuration
                    .session_source,
                SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. })
            );
        let _admission = if is_delegated_input {
            None
        } else {
            let Some(admission) = session.services.extensions.admit_turn_start() else {
                return Ok(TurnInputSubmission::NotSubmitted {
                    reason: NotSubmittedReason::ServerDraining,
                });
            };
            Some(admission)
        };
        let Some(turn_context) = self
            .settings
            .apply_started(session, submission_id, TurnStartKind::User)
            .await?
        else {
            unreachable!("explicit user input can enter Plan mode");
        };
        turn_context
            .turn_metadata_state
            .apply_start_responsesapi_client_metadata(self.client);
        session
            .maybe_emit_model_warnings_for_turn(turn_context.as_ref())
            .await;
        if let Some(context) = self.additional_context {
            turn_context.extension_data.insert(context);
        }
        let mut task_input = Vec::new();
        if !matches!(&self.input, SubmittedTurnInput::UserInput { content, .. } if content.is_empty())
        {
            task_input.push(pending_turn_input(session, self.input, self.metadata).await);
        } else if turn_context
            .turn_metadata_state
            .current_turn_trigger()
            .as_deref()
            == Some("resume_interrupted_task")
        {
            // Keep the interrupted task as the causal parent across empty retries, including
            // cold resumes. Never search backwards for an unrelated user prompt.
            let task_id = {
                let state = session.state.lock().await;
                state
                    .turn_attribution
                    .as_ref()
                    .filter(|turn| {
                        Some(&turn.turn_id) == state.last_started_turn_id.as_ref()
                            && turn.turn_trigger.as_deref() == Some("resume_interrupted_task")
                    })
                    .and_then(|turn| turn.parent_turn_id.clone())
                    .or_else(|| state.last_started_turn_id.clone())
            };
            if let Some(id) = &task_id {
                turn_context
                    .turn_metadata_state
                    .set_parent_turn_id(id.clone());
            }
            turn_context.extension_data.insert(ResumedTask(task_id));
            if crate::external_runtime::is_native_model(&turn_context.model_info().slug) {
                // A native runtime owns its transcript and needs a prompt to continue.
                let resume: ResponseItem = ContextualUserFragment::into(
                    InternalModelContextFragment::new(
                        InternalContextSource::from_static("resume_interrupted_task"),
                        "The previous turn was interrupted and the user asked to resume it. Continue the unfinished work from the saved conversation. Check the current state before repeating actions that may already have completed. If nothing is unfinished, say so and stop.",
                    ),
                );
                task_input.push(TurnInput::ResponseItem(resume.into()));
            }
        }
        Ok(session
            .spawn_task(turn_context, task_input, RegularTask::new())
            .await)
    }
}

async fn start_or_steer(
    session: &Arc<Session>,
    dispatch_span: &tracing::Span,
    request: WithTurnExtensionData<TurnInputRequest>,
    expected_turn_id: Option<String>,
    submission_id: String,
    realtime_admission: Option<RealtimeAdmission<'_>>,
) -> CodexResult<TurnInputSubmission> {
    match &request.request.input {
        SubmittedTurnInput::UserInput { .. } => {}
        _ if expected_turn_id.is_some() => {
            return Err(CodexErr::InvalidRequest(
                "only user input can steer a turn".to_string(),
            ));
        }
        SubmittedTurnInput::InterAgentCommunication(_) => {
            return agent::submit(session, request, submission_id).await;
        }
        SubmittedTurnInput::ResponseItem(ResponseItem::FunctionCallOutput {
            call_id: None,
            ..
        })
        | SubmittedTurnInput::AnnotatedResponseItem(AnnotatedResponseItem {
            item: ResponseItem::FunctionCallOutput { call_id: None, .. },
            ..
        }) => {}
        _ => {
            return Err(CodexErr::InvalidRequest(
                "only user input, agent messages, or standalone function-call outputs \
                 can start or steer a turn"
                    .to_string(),
            ));
        }
    }
    // Serialize starts against native continuation admission, but do not delay explicit steers.
    let _native_admission = if expected_turn_id.is_none() {
        let Ok(admission) = session
            .external_runtime
            .continuation_admission
            .acquire()
            .await
        else {
            return Ok(TurnInputSubmission::NotSubmitted {
                reason: NotSubmittedReason::ServerDraining,
            });
        };
        Some(admission)
    } else {
        None
    };
    let offer = TurnOffer::prepare(session, request, realtime_admission).await?;
    session
        .admit_offer(
            offer,
            dispatch_span,
            expected_turn_id.as_deref(),
            submission_id,
        )
        .await
}

#[expect(
    clippy::await_holding_invalid_type,
    reason = "the previous turn check and idle reservation must be atomic"
)]
async fn start_if_idle(
    session: &Arc<Session>,
    request: WithTurnExtensionData<TurnInputRequest>,
    submission_id: String,
    kind: TurnStartKind,
    expected_previous_turn_id: Option<String>,
    realtime_admission: Option<RealtimeAdmission<'_>>,
    goal_daybreak: Option<Arc<GoalDaybreakAdmission>>,
) -> CodexResult<TurnInputSubmission> {
    let WithTurnExtensionData {
        mut request,
        mut turn_extension_init,
    } = request;
    let queued_daybreak = turn_extension_init
        .as_mut()
        .and_then(codex_extension_api::ExtensionDataInit::remove::<DaybreakTurnAdmission>);
    if queued_daybreak.is_some() {
        // The queue attaches only a one-shot preference, not new thread defaults.
        turn_extension_init = None;
    }
    let input_metadata =
        take_input_metadata(&session.context_ids, &mut request, realtime_admission);
    let TurnInputRequest {
        input,
        thread_settings,
        start,
        additional_context,
        responsesapi_client_metadata,
        ..
    } = request;
    if expected_previous_turn_id.is_none() && session.input_queue.has_trigger_turn_mailbox_items() {
        return Ok(TurnInputSubmission::NotSubmitted {
            reason: NotSubmittedReason::PendingTriggerTurn,
        });
    }
    // Preserve current-Plan rejection before reservation and settings errors.
    // The commit-time decision also checks the proposed mode.
    if kind == TurnStartKind::Automatic
        && !kind.permits_mode(session.collaboration_mode().await.mode)
    {
        return Ok(TurnInputSubmission::NotSubmitted {
            reason: NotSubmittedReason::PlanMode,
        });
    }

    let _admission = session.services.extensions.admit_turn_start();
    // A one-shot review delegate completes its already-running parent's work.
    // Its explicit input carries parent lineage; automatic starts do not qualify.
    if _admission.is_none()
        && !(kind == TurnStartKind::User
            && start.parent_turn_id.is_some()
            && matches!(
                session
                    .state
                    .lock()
                    .await
                    .session_configuration
                    .session_source,
                SessionSource::SubAgent(SubAgentSource::Review)
            ))
    {
        return Ok(TurnInputSubmission::NotSubmitted {
            reason: NotSubmittedReason::ServerDraining,
        });
    }

    let turn_state = {
        let mut active_turn = session.active_turn.lock().await;
        if let Some(expected) = expected_previous_turn_id {
            let state = session.state.lock().await;
            // A registered successor already owns this work, even if it is still running.
            // An unregistered reservation can still fail to start and must be retried.
            if state.last_started_turn_id.as_ref() != Some(&expected)
                && (state.last_started_turn_id.is_some() || active_turn.is_none())
            {
                return Ok(TurnInputSubmission::NotSubmitted {
                    reason: NotSubmittedReason::Superseded,
                });
            }
        }
        if active_turn.is_some() {
            return Ok(TurnInputSubmission::NotSubmitted {
                reason: NotSubmittedReason::NotIdle,
            });
        }
        // Idle observers can retry a failed turn. Check before reserving so a permanent
        // stop cannot create a loop of new turns that never reach the provider.
        if kind != TurnStartKind::User {
            session.check_rollout_budget()?;
        }
        let active_turn = active_turn.get_or_insert_with(ActiveTurn::default);
        Arc::clone(&active_turn.turn_state)
    };

    if session.input_queue.has_trigger_turn_mailbox_items() {
        session.clear_taskless_turn(&turn_state).await;
        session.maybe_start_turn_for_pending_work().await;
        return Ok(TurnInputSubmission::NotSubmitted {
            reason: NotSubmittedReason::PendingTriggerTurn,
        });
    }

    // The goal extension submits a steering item, not a replacement client
    // map. A user submission with the same trigger or key is still client input.
    let goal_continuation = kind == TurnStartKind::Automatic
        && matches!(&input, SubmittedTurnInput::ResponseItem(_))
        && start.turn_trigger.as_deref() == Some("goal");
    let mut settings = match PreparedTurnInputSettings::prepare(
        session,
        WithTurnExtensionData {
            request: thread_settings,
            turn_extension_init,
        },
        start,
    )
    .await
    {
        Ok(settings) => settings,
        Err(error) => {
            session.clear_taskless_turn(&turn_state).await;
            return Err(error);
        }
    };
    settings.goal_daybreak = goal_daybreak;
    settings.queued_daybreak = queued_daybreak.filter(|_| kind == TurnStartKind::User);
    let turn_context = match settings
        .apply_started(session, submission_id.clone(), kind)
        .await
    {
        Ok(Some(turn_context)) => turn_context,
        Ok(None) => {
            session.clear_taskless_turn(&turn_state).await;
            return Ok(TurnInputSubmission::NotSubmitted {
                reason: NotSubmittedReason::PlanMode,
            });
        }
        Err(error) => {
            session.clear_taskless_turn(&turn_state).await;
            return Err(error);
        }
    };
    turn_context
        .turn_metadata_state
        .apply_start_responsesapi_client_metadata(responsesapi_client_metadata);
    session
        .maybe_emit_model_warnings_for_turn(turn_context.as_ref())
        .await;

    let mut additional_context = additional_context.map(SubmittedAdditionalContext::from);
    if goal_continuation
        && !crate::external_runtime::is_native_model(&turn_context.model_info().slug)
        && let Some(context) = additional_context.take()
    {
        turn_context
            .extension_data
            .get_or_init(super::turn_recording::PendingToolContext::default)
            .lock()
            .await
            .push(AdditionalContextState::new(
                context.entries.iter(),
                session.enabled(Feature::UntrustedAsToolOutput),
                &turn_context.session_telemetry,
                &session.context_ids,
            ));
    }
    let mut task_input = Vec::new();
    let mut queued = None;
    match kind {
        TurnStartKind::User => {
            session.clear_connector_selection().await;
            task_input.push(pending_turn_input(session, input, input_metadata).await);
        }
        TurnStartKind::Automatic | TurnStartKind::Recovery => {
            // Empty automatic user input resumes sampling without a new message.
            if !matches!(&input, SubmittedTurnInput::UserInput { .. }) {
                // Automatic turns drain their queued input before sampling. Keep the
                // context and the input it describes together for the first request.
                queued = Some(Box::new(InputQueueEntry {
                    input: pending_turn_input(session, input, input_metadata).await,
                    additional_context: additional_context.take(),
                }));
            }
        }
    }
    if let Some(context) = additional_context {
        turn_context.extension_data.insert(context);
    }
    Ok(session
        .start_reserved_task(turn_context, &turn_state, task_input, queued)
        .await)
}

impl Session {
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "deliver context atomically to its originating turn"
    )]
    pub(crate) async fn inject_untrusted_context_for_turn(
        &self,
        turn_id: &str,
        key: &str,
        value: String,
    ) {
        let mut active = self.active_turn.lock().await;
        let Some(task) = active
            .as_mut()
            .and_then(ActiveTurn::task_mut)
            .filter(|task| task.turn_context.sub_id == turn_id)
        else {
            return;
        };
        let section = AdditionalContextState::new(
            &BTreeMap::from([(
                key.to_owned(),
                AdditionalContextEntry::new(value, AdditionalContextKind::Untrusted),
            )]),
            self.enabled(Feature::UntrustedAsToolOutput),
            &task.turn_context.session_telemetry,
            &self.context_ids,
        )
        .extending();
        if crate::external_runtime::is_native_model(&task.turn_context.model_info().slug) {
            let input = self.render_native_additional_context(section, /*source*/ None);
            task.pending_input.extend(input);
            return;
        }
        // Tool-produced context belongs after tool results and before the next prompt.
        task.turn_context
            .extension_data
            .get_or_init(super::turn_recording::PendingToolContext::default)
            .lock()
            .await
            .push(section);
    }

    /// Called under the active-turn lock when registering a task (or a realtime transcript turn).
    pub(crate) async fn record_started_turn(
        &self,
        turn_id: &str,
        attribution: Option<codex_history::TurnAttribution>,
    ) -> TaskMail {
        let mut state = self.state.lock().await;
        state.last_started_turn_id = Some(turn_id.to_owned());
        let mut mail = TaskMail::default();
        if let Some(attribution) = attribution {
            state.turn_attribution = Some(attribution);
            // Capture at registration, not reservation: hosted mail can arrive during setup.
            let through = std::mem::take(&mut state.pending_recorded_mail_sequence);
            if through > 0 {
                let items = state.history.annotated_items();
                let sampled = crate::context_manager::sampled_through(items);
                mail.0.extend(items.iter().filter_map(|item| {
                    let seq = item.metadata.as_ref()?.history_sequence?;
                    (seq > sampled
                        && seq <= through
                        && matches!(item.item.as_ref(), ResponseItem::AgentMessage { .. }))
                    .then_some(seq)
                }));
            }
        }
        mail
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "The admission lock keeps the previous turn stable while capturing its attribution."
    )]
    pub(crate) async fn reserve_pending_work_turn(&self) -> Option<PendingWorkTurnReservation> {
        let mut active_turn = self.active_turn.lock().await;
        if active_turn.is_some() || self.turn_starts_closed() {
            return None;
        }
        let from_recorded_mail = !self.input_queue.has_pending_mailbox_items();
        let recorded_terminal = {
            let mut state = self.state.lock().await;
            // An intervening turn may already have sampled the durable injection.
            let sampled = if state.pending_recorded_mail_sequence > 0 {
                crate::context_manager::sampled_through(state.history.annotated_items())
            } else {
                0
            };
            if from_recorded_mail && state.pending_recorded_mail_sequence <= sampled {
                state.pending_recorded_mail_sequence = 0;
                return None;
            }
            state.pending_recorded_mail_sequence > 0
                && state.pending_terminal_result_sequence > sampled
        };
        let has_trigger_turn = self.input_queue.has_trigger_turn_mailbox_items();
        if !has_trigger_turn
            && !self.has_outstanding_durable_sleep()
            && !self.should_wake_on_agent_messages().await
        {
            return None;
        }
        // Triggered mail and durable sleep bypass start_if_idle. Leave their mail
        // pending rather than consuming it to start a turn that the work gate will refuse.
        if let Err(error) = self.check_rollout_budget() {
            tracing::debug!(%error, "rollout budget stopped a pending-work wake");
            return None;
        }
        // Explicit follow-ups and terminal child results finish already-admitted work.
        // Ordinary messages still need admission, even when their writes are tracked.
        let admission = if has_trigger_turn
            || recorded_terminal
            || self
                .input_queue
                .has_mailbox_items_matching(crate::PendingAgentMessage::is_terminal_result)
        {
            None
        } else {
            Some(self.services.extensions.admit_turn_start()?)
        };
        let active_turn = active_turn.insert(ActiveTurn::default());
        active_turn.from_recorded_mail = from_recorded_mail;
        let previous_options = if has_trigger_turn {
            Default::default()
        } else {
            self.agent_message_wake_options().await
        };
        Some(PendingWorkTurnReservation {
            turn_state: Arc::clone(&active_turn.turn_state),
            previous_options,
            admission,
            mailbox_wake: !from_recorded_mail && !has_trigger_turn,
        })
    }

    async fn agent_message_wake_options(&self) -> TurnStartOptions {
        let state = self.state.lock().await;
        let mut options = state
            .turn_attribution
            .as_ref()
            .map(codex_history::TurnAttribution::start_options)
            .unwrap_or_default();
        options.cyber_access_program = state
            .reference_context_item()
            .and_then(|context| context.cyber_access_program);
        options
    }

    /// Revalidates a reserved wake and selects its settings before any mail is consumed.
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "capture wake settings and cancel rejected reservations under the admission lock"
    )]
    pub(crate) async fn pending_work_turn_configuration(
        &self,
        turn_state: &Arc<tokio::sync::Mutex<TurnState>>,
    ) -> Option<SessionConfiguration> {
        // Discovery can outlive an interrupt or a settings update. Keep cancellation
        // atomic with admission so newly arriving mail can retry a rejected wake.
        let mut active = self.active_turn.lock().await;
        if active
            .as_ref()
            .is_none_or(|turn| !Arc::ptr_eq(&turn.turn_state, turn_state))
        {
            return None;
        }
        let has_trigger_turn = self.input_queue.has_trigger_turn_mailbox_items();
        let state = self.state.lock().await;
        let configuration = &state.session_configuration;
        if (self.enabled(Feature::WakeOnAgentMessages)
            && !has_trigger_turn
            && !active
                .as_mut()
                .and_then(ActiveTurn::input_mut)
                .is_some_and(|queue| queue.has_user_input())
            && !self.has_outstanding_durable_sleep()
            && !TurnStartKind::Automatic
                .permits_mode(configuration.step_settings.collaboration_mode.mode))
            || configuration
                .step_settings
                .validate(&configuration.step_settings_constraints(&configuration.environments))
                .is_err()
        {
            *active = None;
            self.external_runtime.turn_finished.notify_waiters();
            return None;
        }
        Some(configuration.clone())
    }

    /// Only retry an overflowing wake after its previous prompt made progress.
    pub(crate) async fn advance_native_mail(&self, delivered: u64, pending: Option<u64>) {
        let wake =
            self.has_outstanding_durable_sleep() || self.should_wake_on_agent_messages().await;
        let mut state = self.state.lock().await;
        // A later prompt in this turn can drain a previously scheduled wake.
        if state.pending_recorded_mail_sequence <= delivered {
            state.pending_recorded_mail_sequence = 0;
        }
        if state.pending_terminal_result_sequence <= delivered {
            state.pending_terminal_result_sequence = 0;
        }
        if wake && let Some(pending) = pending {
            state.pending_recorded_mail_sequence =
                state.pending_recorded_mail_sequence.max(pending);
        }
    }

    pub(crate) async fn should_wake_on_agent_messages(&self) -> bool {
        if !self.features.enabled(Feature::WakeOnAgentMessages) || self.is_interrupted() {
            return false;
        }

        let state = self.state.lock().await;
        let config = &state.session_configuration;
        !config.session_source.is_non_root_agent()
            && TurnStartKind::Automatic.permits_mode(config.step_settings.collaboration_mode.mode)
    }

    pub(crate) async fn clear_taskless_turn(
        &self,
        turn_state: &Arc<tokio::sync::Mutex<TurnState>>,
    ) -> bool {
        let mut active_turn_guard = self.active_turn.lock().await;
        if let Some(active_turn) = active_turn_guard.as_ref()
            && active_turn.task().is_none()
            && Arc::ptr_eq(&active_turn.turn_state, turn_state)
        {
            let removed = active_turn_guard.take();
            drop(active_turn_guard);
            drop(removed);
            self.external_runtime.turn_finished.notify_waiters();
            true
        } else {
            false
        }
    }

    async fn admit_offer(
        self: &Arc<Self>,
        mut offer: TurnOffer,
        dispatch_span: &tracing::Span,
        expected_turn_id: Option<&str>,
        submission_id: String,
    ) -> CodexResult<TurnInputSubmission> {
        let reject = |reason| Ok(TurnInputSubmission::NotSubmitted { reason });
        enum Pending {
            Start,
            Interrupt(tokio_util::sync::CancellationToken),
            WaitForNativeTurn,
            Prepare(Weak<TurnContext>),
        }

        let wait_for_native_turn = expected_turn_id.is_none()
            && matches!(
                NativeRuntime::for_model(self.collaboration_mode().await.model()),
                Some((NativeRuntime::ClaudeCode | NativeRuntime::CursorAgent, _))
            );
        // Input ordering can wait for persistence. Keep the offer intact until
        // we can commit to the same running task, even if its turn ID is reused.
        let mut prepared = None;
        let (settings, accepted) = loop {
            // Register before inspecting the slot so terminal publication cannot be missed.
            let native_finished = self.external_runtime.turn_finished.notified();
            let next = {
                // Only a realtime handoff needs a second lock at commit. Ordinary
                // submissions should never wait for an unrelated publisher.
                let (mut active, mut realtime) = if let Some(history) = &self.realtime_history
                    && prepared.is_some()
                    && offer.metadata.realtime_handoff_id.is_some()
                {
                    let (active, history) = self.lock_active_with(history).await;
                    (active, Some(history))
                } else {
                    (self.active_turn.lock().await, None)
                };
                if wait_for_native_turn
                    && active.as_mut().is_some_and(|turn| {
                        turn.task().is_none()
                            && (turn.is_finishing()
                                || turn.input_mut().is_some_and(|queue| !queue.is_empty()))
                    })
                {
                    Pending::WaitForNativeTurn
                } else if let Some(interrupt) = active
                    .as_ref()
                    .and_then(|turn| turn.sampling_interrupt.as_ref())
                    .filter(|interrupt| interrupt.is_requested())
                {
                    if expected_turn_id.is_some() {
                        return reject(NotSubmittedReason::NoActiveTurn);
                    }
                    Pending::Interrupt(interrupt.finished.clone())
                } else if let Some(task) = active.as_mut().and_then(ActiveTurn::task_mut) {
                    if let Err(reason) = offer.check_steer(task, expected_turn_id) {
                        return reject(reason);
                    }
                    if let SubmittedTurnInput::UserInput { content, .. } = &offer.input
                        && matches!(
                            NativeRuntime::for_model(&task.turn_context.model_info().slug),
                            Some((NativeRuntime::Agy, _))
                        )
                    {
                        crate::external_runtime::validate_agy_attachments(content)
                            .map_err(|error| CodexErr::InvalidRequest(error.to_string()))?;
                    }
                    let slot = Arc::downgrade(&task.turn_context);
                    if let Some((_, input)) = prepared
                        .take()
                        .filter(|(target, _)| Weak::ptr_eq(target, &slot))
                    {
                        break self.commit_steer(
                            task,
                            offer,
                            input,
                            realtime.as_deref_mut(),
                            dispatch_span,
                        );
                    }
                    Pending::Prepare(slot)
                } else if expected_turn_id.is_some() {
                    return reject(NotSubmittedReason::NoActiveTurn);
                } else {
                    Pending::Start
                }
            };
            match next {
                Pending::Start => return offer.start(self, submission_id).await,
                Pending::Interrupt(finished) => {
                    // Start a new turn only after the old terminal event is published.
                    tokio::select! {
                        () = finished.cancelled() => {}
                        () = self.services.local_agent_runtime.shutdown.cancelled() => return reject(NotSubmittedReason::ServerDraining),
                    }
                }
                Pending::WaitForNativeTurn => {
                    tokio::select! {
                        () = native_finished => {}
                        () = self.services.local_agent_runtime.shutdown.cancelled() => return reject(NotSubmittedReason::ServerDraining),
                    }
                }
                Pending::Prepare(slot) => {
                    let input = if matches!(offer.input, SubmittedTurnInput::UserInput { .. }) {
                        offer.metadata.acceptance_order =
                            Some(self.reserve_user_input_order().await);
                        None
                    } else {
                        Some(
                            pending_turn_input(self, offer.input.clone(), offer.metadata.clone())
                                .await,
                        )
                    };
                    prepared = Some((slot, input));
                }
            }
        };
        settings.apply_steered(self, submission_id).await?;
        Ok(accepted)
    }

    /// Publish the input, metadata and handoff together while the task is locked.
    fn commit_steer(
        &self,
        active_task: &mut RunningTask,
        offer: TurnOffer,
        pending: Option<TurnInput>,
        realtime: Option<&mut RealtimeHistoryState>,
        dispatch_span: &tracing::Span,
    ) -> (PreparedTurnInputSettings, TurnInputSubmission) {
        let active_turn_id = &active_task.turn_context.sub_id;
        active_task
            .turn_context
            .turn_metadata_state
            .update_responsesapi_client_metadata(offer.client);
        let user_item_uuid = offer.metadata.user_item_uuid;
        let mut input = match offer.input {
            SubmittedTurnInput::UserInput { content, client_id } => TurnInput::UserInput {
                content,
                client_id,
                metadata: offer.metadata,
            },
            _ => pending
                .unwrap_or_else(|| unreachable!("non-user steers are prepared before publication")),
        };
        // The first visible item can be a steer when a turn starts with context alone.
        // Keep the sender's output kind but never promote this delivery to the opener.
        if let TurnInput::FunctionCallOutput { is_steer, .. } = &mut input {
            *is_steer = true;
        }
        if let Some(realtime) = realtime
            && let TurnInput::UserInput { metadata, .. } = &input
            && let Some(id) = metadata.realtime_handoff_id
        {
            realtime.bind_handoff_to_turn(id, active_turn_id);
        }
        let user_steer =
            matches!(&input, TurnInput::UserInput { metadata, .. } if metadata.origin.is_user());
        let queue = &mut active_task.pending_input;
        // Keep the steer and its delivery hold in the same batch, even if
        // verification opens after the message arrives.
        if user_steer {
            queue.queued_steer = Some(
                self.services
                    .elicitations
                    .on_user_steer(&active_task.turn_context.retained_prompts),
            );
        }
        self.input_queue.enqueue_and_notify(
            queue,
            [InputQueueEntry {
                input,
                additional_context: offer.additional_context,
            }],
        );
        if let Some(link) = active_task.span_link.clone() {
            link.add_to(dispatch_span);
        }
        let accepted = TurnInputSubmission::Steered {
            user_item_uuid,
            turn_id: active_turn_id.clone(),
            root_turn_id: active_task.turn_context.root_turn_id(),
        };
        (offer.settings, accepted)
    }
}

async fn pending_turn_input(
    session: &Session,
    input: SubmittedTurnInput,
    input_metadata: UserInputMetadata,
) -> TurnInput {
    let (retain, kind) = match &input {
        SubmittedTurnInput::AnnotatedResponseItem(input) => {
            (input.annotations.retain, input.annotations.kind)
        }
        _ => (false, None),
    };
    match input {
        SubmittedTurnInput::UserInput { content, client_id } => TurnInput::UserInput {
            content,
            client_id,
            metadata: super::UserInputMetadata {
                acceptance_order: Some(session.reserve_user_input_order().await),
                ..input_metadata
            },
        },
        SubmittedTurnInput::ResponseItem(mut item)
        | SubmittedTurnInput::AnnotatedResponseItem(AnnotatedResponseItem { mut item, .. })
            if matches!(
                &item,
                ResponseItem::FunctionCallOutput { call_id: None, .. }
            ) =>
        {
            // Item lifecycle events use the same ID as the saved response item.
            session.assign_missing_response_item_id(&mut item);
            let metadata = (retain
                && session.enabled(Feature::RetainClientToolOutputs)
                && matches!(item, ResponseItem::FunctionCallOutput { name: Some(_), .. }))
            .then(|| CodexHarnessMetadata {
                retain_across_windows: Some(true),
                ..Default::default()
            });
            TurnInput::FunctionCallOutput {
                item: ResponseItemEnvelope {
                    item: item.into(),
                    metadata,
                },
                kind,
                is_steer: false,
                original: None,
            }
        }
        SubmittedTurnInput::ResponseItem(item)
        | SubmittedTurnInput::AnnotatedResponseItem(AnnotatedResponseItem { item, .. }) => {
            TurnInput::ResponseItem(item.into())
        }
        SubmittedTurnInput::InterAgentCommunication(communication) => {
            TurnInput::InterAgentCommunication(communication.into())
        }
    }
}
