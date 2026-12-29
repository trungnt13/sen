use super::super::decision_log::DecisionApiOutcome;
use super::super::decision_log::DecisionDisposition;
use super::super::decision_log::DecisionPurpose;
use super::super::session::Session;
use super::super::step_context::StepContext;
use super::super::step_settings::ResolvedStepSettings;
use super::super::turn_context::TurnContext;
use super::ORDINARY_EFFORTS;
use super::RUBRIC_END;
use super::RUBRIC_START;
use super::STEERING_GUIDANCE;
use super::System1Baseline;
use super::TOOL_RESULT_GUIDANCE;
use super::TURN_START_GUIDANCE;
use super::allowed_efforts;
use super::baseline_effort;
use super::describe_efforts;
use super::opening_max_only;
use super::ordinary_agent_session;
use super::system1_rubric_override;
use crate::context::world_state::SelfReasoningState;
use crate::state::ActiveTurn;
use crate::state::TurnState;
use codex_config::System1Config;
use codex_config::System1Trigger;
use codex_extension_api::ExtensionData;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::openai_models::ToolMode;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::TurnSettingsUpdateOutcome;
use std::sync::Arc;
use std::sync::Weak;
use tokio::sync::Mutex;
use tokio::time::Instant;

pub(in crate::session) struct SelfReasoningStep {
    pub(in crate::session) expected: Arc<ResolvedStepSettings>,
    pub(in crate::session) target: Weak<Mutex<TurnState>>,
    pub(in crate::session) revision: SelfReasoningRevision,
}

pub(in crate::session) struct SelfReasoningOverride(pub(in crate::session) Arc<SelfReasoningStep>);

pub(in crate::session) struct SelfReasoningRevision {
    mode: u64,
    baseline: Option<Arc<System1Baseline>>,
}

impl SelfReasoningRevision {
    pub(in crate::session) fn matches(&self, session: &Session, turn: &TurnContext) -> bool {
        let mode = session.system1_state(turn.config.system1.enabled, /*initial_revision*/ 0);
        let baseline = turn.extension_data.get::<System1Baseline>();
        self.mode == mode.revision
            && match (&self.baseline, baseline) {
                (Some(expected), Some(current)) => Arc::ptr_eq(expected, &current),
                (None, None) => true,
                (None, Some(_)) | (Some(_), None) => false,
            }
    }
}

impl Session {
    pub(super) fn self_reasoning_choices(
        &self,
        config: &System1Config,
        model: &ModelInfo,
        source: &SessionSource,
    ) -> impl Iterator<Item = &'static ReasoningEffort> + Clone {
        let eligible = self.system1_features_enabled()
            && config.update_on.contains(&System1Trigger::ToolResult)
            && !crate::external_runtime::is_native_model(&model.slug)
            && self
                .services
                .inference()
                .client
                .reasoning_effort_override_enabled(model);
        let excludes_max = opening_max_only(model);
        allowed_efforts(config, model, source)
            .filter(move |effort| eligible && (!excludes_max || **effort != ReasoningEffort::Max))
    }

    fn self_reasoning_available(&self, turn: &TurnContext, model: &ModelInfo) -> bool {
        turn.config.system1.is_self_directed()
            && self.system1_enabled(turn.config.system1.enabled)
            && !self.system1_paused()
            && turn.code_mode_available
            && matches!(
                crate::tools::effective_tool_mode(turn, model),
                ToolMode::CodeMode | ToolMode::CodeModeOnly
            )
    }

    pub(in crate::session) fn capture_self_reasoning_step(
        &self,
        turn: &TurnContext,
        settings: &Arc<ResolvedStepSettings>,
        active: Option<&ActiveTurn>,
        thread_source: Option<&codex_protocol::protocol::ThreadSource>,
    ) -> Option<SelfReasoningStep> {
        if !self.self_reasoning_available(turn, &settings.model_info)
            || !ordinary_agent_session(&turn.session_source, thread_source)
            || settings
                .effective_reasoning_effort()
                .is_some_and(|effort| !ORDINARY_EFFORTS.contains(&effort))
            || self
                .self_reasoning_choices(
                    &turn.config.system1,
                    &settings.model_info,
                    &turn.session_source,
                )
                .nth(1)
                .is_none()
        {
            return None;
        }
        let active = active?;
        active.task_for(turn)?;
        Some(SelfReasoningStep {
            expected: Arc::clone(settings),
            target: Arc::downgrade(&active.turn_state),
            revision: SelfReasoningRevision {
                mode: self
                    .system1_state(turn.config.system1.enabled, /*initial_revision*/ 0)
                    .revision,
                baseline: turn.extension_data.get::<System1Baseline>(),
            },
        })
    }

    pub(crate) fn self_reasoning_state(
        &self,
        turn: &TurnContext,
        step_store: &ExtensionData,
    ) -> Option<SelfReasoningState> {
        let expected = &step_store.get::<SelfReasoningStep>()?.expected;
        Some(SelfReasoningState {
            baseline: baseline_effort(turn, &expected.model_info),
            last: expected
                .effective_reasoning_effort()
                .map_or_else(|| "unspecified".into(), |effort| effort.to_string()),
        })
    }

    pub(crate) fn self_reasoning_policy(
        &self,
        turn: &TurnContext,
        step_store: &ExtensionData,
    ) -> Option<(String, Vec<(String, String)>)> {
        let captured = step_store.get::<SelfReasoningStep>()?;
        let model = &captured.expected.model_info;
        let config = &turn.config.system1;
        let allowed = self.self_reasoning_choices(config, model, &turn.session_source);
        let rubric = system1_rubric_override(turn, model).map_or_else(
            || {
                format!(
                    "{RUBRIC_START}At the start of a task: {TURN_START_GUIDANCE}\n\nAfter the user steers: {STEERING_GUIDANCE}\n\nAfter a tool result: {TOOL_RESULT_GUIDANCE}{RUBRIC_END}"
                )
            },
            str::to_owned,
        );
        Some((rubric, describe_efforts(config, model, allowed)))
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn update_reasoning_effort(
        self: &Arc<Self>,
        step: &StepContext,
        effort: ReasoningEffort,
    ) -> bool {
        let Some(captured) = step.extension_data.get::<SelfReasoningStep>() else {
            return false;
        };
        let started = Instant::now();
        let previous = captured.expected.effective_reasoning_effort();
        let same_effort = previous.as_ref() == Some(&effort);
        let attempt = self.system1_decision_log(&step.turn.config).map(|log| {
            log.start(
                Some(&step.turn.sub_id),
                DecisionPurpose::SelfDirected,
                previous,
            )
        });
        let outcome = self
            .apply_self_reasoning_effort(step, &captured, effort.clone())
            .await;
        let disposition = match outcome {
            TurnSettingsUpdateOutcome::Applied if same_effort => DecisionDisposition::Unchanged,
            TurnSettingsUpdateOutcome::Applied => DecisionDisposition::Applied,
            TurnSettingsUpdateOutcome::Rejected { .. } => DecisionDisposition::Rejected,
            TurnSettingsUpdateOutcome::TargetUnavailable => DecisionDisposition::TargetUnavailable,
        };
        self.record_system1_decision(disposition, /*error*/ None, started.elapsed());
        if let Some(attempt) = attempt {
            attempt.finish(DecisionApiOutcome::NotUsed, disposition, Some(effort));
        }
        matches!(
            disposition,
            DecisionDisposition::Applied | DecisionDisposition::Unchanged
        )
    }

    pub(in crate::session) fn self_reasoning_effort_allowed(
        &self,
        turn: &TurnContext,
        model: &ModelInfo,
        effort: &ReasoningEffort,
    ) -> bool {
        self.self_reasoning_available(turn, model)
            && self
                .self_reasoning_choices(&turn.config.system1, model, &turn.session_source)
                .any(|level| level == effort)
    }
}
