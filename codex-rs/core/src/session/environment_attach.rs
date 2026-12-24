//! Attach a prepared environment to the active turn and the thread's inherited settings.

use super::Session;
use super::Submission;
use super::SubmissionOp;
use super::environment::validate_environment_configs;
use super::new_submission_id;
use super::thread_settings;
use crate::CodexThread;
use crate::environment_selection::validate_environment_ids_and_cwds;
use crate::state::ActiveTurn;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::protocol::TurnEnvironmentRequest;
use codex_protocol::protocol::TurnEnvironmentSelection;
use codex_protocol::protocol::W3cTraceContext;
use tokio::sync::oneshot;

pub(crate) struct EnvironmentAttach {
    turn_id: String,
    environment: TurnEnvironmentRequest,
    reply: oneshot::Sender<CodexResult<()>>,
}

impl CodexThread {
    /// Adds a prepared environment to the next step and to this thread's settings for later turns.
    pub async fn attach_environment(
        &self,
        turn_id: String,
        environment: TurnEnvironmentRequest,
        trace: Option<W3cTraceContext>,
    ) -> CodexResult<()> {
        let (reply, outcome) = oneshot::channel();
        self.io
            .submit_with_id(Box::new(Submission {
                id: new_submission_id(),
                op: SubmissionOp::AttachEnvironment(Box::new(EnvironmentAttach {
                    turn_id,
                    environment,
                    reply,
                })),
                trace,
                turn_extension_init: None,
                parent_turn_id: None,
                root_turn_id: None,
                residency_guard: None,
                message_delivery: None,
            }))
            .await?;
        tokio::select! {
            biased;
            result = outcome => result.unwrap_or(Err(CodexErr::InternalAgentDied)),
            () = self.io.session_loop_termination.clone() => Err(CodexErr::InternalAgentDied),
        }
    }
}

impl EnvironmentAttach {
    pub(super) async fn apply(self, session: &Session, submission_id: String) {
        let _settings_guard = thread_settings::acquire_persistence_lock(session).await;
        let result = session
            .append_environment(&self.turn_id, self.environment)
            .await;
        if result.is_ok() {
            thread_settings::emit_applied(
                session,
                submission_id,
                session.thread_settings_snapshot().await,
            )
            .await;
        }
        let _ = self.reply.send(result);
    }
}

impl Session {
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "validate and publish both lists under the active turn and session locks"
    )]
    async fn append_environment(
        &self,
        turn_id: &str,
        environment: TurnEnvironmentRequest,
    ) -> CodexResult<()> {
        let active = self.active_turn.lock().await;
        let mut state = self.state.lock().await;
        let task = active
            .as_ref()
            .and_then(ActiveTurn::task)
            .filter(|task| {
                task.turn_context.sub_id == turn_id && !task.cancellation_token.is_cancelled()
            })
            .ok_or_else(|| {
                CodexErr::InvalidRequest("environment attach turn is no longer active".into())
            })?;
        let configuration = &mut state.session_configuration;
        if crate::external_runtime::is_native_model(&task.turn_context.model_info().slug)
            || crate::external_runtime::is_native_model(
                configuration.step_settings.collaboration_mode.model(),
            )
        {
            return Err(CodexErr::InvalidRequest(
                "Native runtime environments cannot change during a turn".into(),
            ));
        }

        let selection =
            TurnEnvironmentSelection::new(environment, &self.services.selected_capability_roots);
        let bindings = &self.services.turn_environments;
        let active = bindings.active_bindings();
        let configured = bindings.configured_snapshot_now();
        let mut current = active.all_selections();
        let mut inherited = configuration.environments.clone();
        let contains = |list: &[TurnEnvironmentSelection]| {
            list.iter().any(|existing| {
                existing.environment_id == selection.environment_id && existing.cwd == selection.cwd
            })
        };
        match (contains(&current), contains(&inherited)) {
            (true, true) => return Ok(()),
            // Neither substitute thread defaults for an owner's binding nor
            // promote a turn-only binding into the persisted thread settings.
            (true, false) | (false, true) => {
                return Err(CodexErr::InvalidRequest(
                    "Environment is already bound in only one of the active turn and thread defaults".into(),
                ));
            }
            (false, false) => {}
        }
        for (list, existing) in [(&mut current, &active), (&mut inherited, &configured)] {
            list.push(selection.clone());
            list.sort_by(|a, b| a.environment_id.cmp(&b.environment_id));
            validate_environment_ids_and_cwds(
                &bindings.environment_manager(),
                // Existing offline targets were validated when selected and
                // remain bound even if deregistered. Always validate the new ID.
                list.iter()
                    .filter(|env| {
                        env.environment_id == selection.environment_id
                            || !existing.get(&env.environment_id).is_some_and(|bound| {
                                bound.inherited_offline()
                                    && bound.selection().has_same_workspace(env)
                            })
                    })
                    .map(|env| (env.environment_id.as_str(), &env.cwd)),
            )?;
        }
        validate_environment_configs(
            &current,
            &self.features,
            task.turn_context.config.spawn_environment_ids.as_deref(),
        )
        .and_then(|()| configuration.validate(&inherited))
        .and_then(|()| {
            self.validate_active_step_settings(
                &task.turn_context,
                &task.turn_context.next_step_settings.load(),
                configuration,
                &current,
            )
        })
        .map_err(|error| CodexErr::InvalidRequest(error.to_string()))?;

        bindings.update_thread_selections(&current, &inherited);
        configuration.environments = inherited;
        Ok(())
    }
}
