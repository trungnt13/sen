//! Authorizes a board assignment and pins its recipient until one dispatch attempt.

use crate::CodexThread;
use crate::agent::api::AgentTarget;
use crate::agent::host::AgentRuntimeServices;
use crate::agent::types::AgentMessage;
use crate::agent::types::MessageDeliveryMode;
use crate::agent_communication::AgentCommunicationContext;
use crate::agent_communication::AgentCommunicationKind;
use codex_protocol::AgentPath;
use codex_protocol::ThreadId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::turn_input::TurnStartOptions;
use futures::future::BoxFuture;
use std::sync::Arc;
use uuid::Uuid;

impl CodexThread {
    /// Resolve an owned direct child and validate its board access while it is pinned.
    /// Dropping the returned dispatch without calling it never submits input.
    #[tracing::instrument(skip_all)]
    pub async fn prepare_child_followup(
        self: &Arc<Self>,
        target: &AgentPath,
        parent_turn_id: &str,
        validate_board: impl FnOnce(&CodexThread) -> Result<()> + Send,
    ) -> Result<(
        ThreadId,
        Box<dyn FnOnce(Uuid) -> BoxFuture<'static, Result<()>> + Send>,
    )> {
        let parent_id = self.session.thread_id;
        let runtime = &self.session.services.local_agent_runtime;
        let control = runtime.control(self.session.session_id());
        let parent_path = self
            .session_source
            .get_agent_path()
            .unwrap_or_else(AgentPath::root);
        if !matches!(
            &self.session.agent_runtime,
            AgentRuntimeServices::Controller
        ) || !self
            .multi_agent_version()
            .is_some_and(MultiAgentVersion::uses_v2_runtime)
            || target
                .as_str()
                .rsplit_once('/')
                .is_none_or(|(owner, _)| owner != parent_path.as_str())
        {
            return Err(CodexErr::InvalidRequest(format!(
                "{target} is not a direct child of {parent_path}"
            )));
        }
        let child_id =
            control.resolve_target(parent_id, &AgentTarget::Reference(target.to_string()))?;
        let (turn, cancel) = {
            let active = self.session.active_turn.lock().await;
            let task = active
                .as_ref()
                .and_then(|turn| turn.task.as_ref())
                .filter(|task| {
                    task.turn_context.sub_id == parent_turn_id
                        && !task.cancellation_token.is_cancelled()
                })
                .ok_or_else(|| CodexErr::InvalidRequest("originating turn is not active".into()))?;
            (
                Arc::clone(&task.turn_context),
                task.cancellation_token.clone(),
            )
        };
        let state = runtime.upgrade()?;
        let membership = runtime.admit_start()?;
        let (child, pin) = if let Ok(child) = state.get_thread(child_id).await {
            control.validate_loaded_v2_child(&child, parent_id)?;
            let pin = runtime.pin_v2_residency(&child).await?;
            (child, pin)
        } else {
            let pin = control
                .ensure_v2_agent_loaded(
                    turn.config.as_ref().clone(),
                    child_id,
                    Some(Arc::clone(self)),
                )
                .await?;
            (state.get_thread(child_id).await?, pin)
        };
        let child_path = target.clone();
        if child.session_source.get_agent_path().as_ref() != Some(&child_path)
            || !matches!(
                &child.session.agent_runtime,
                AgentRuntimeServices::Controller
            )
        {
            return Err(CodexErr::InvalidRequest(format!(
                "current child does not own path {child_path}"
            )));
        }
        validate_board(&child)?;
        let options = TurnStartOptions {
            parent_turn_id: Some(parent_turn_id.to_owned()),
            root_turn_id: Some(turn.root_turn_id()),
            initiating_agent_path: Some(parent_path.clone()),
            turn_trigger: turn.turn_metadata_state.current_turn_trigger(),
            cyber_access_program: turn.cyber_access_program,
            ..Default::default()
        };
        let dispatch = move |message_id| -> BoxFuture<'static, _> {
            Box::pin(async move {
                let _membership = membership;
                // Submission returns as soon as the queue takes ownership of the pin.
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => Err(CodexErr::InvalidRequest(
                        "originating turn was interrupted".into(),
                    )),
                    result = async move {
                        let communication = AgentMessage::Plaintext(format!(
                            "Use the message-board read_post tool with message_id {message_id} to read your follow-up task."
                        )).into_communication(parent_path, child_path, MessageDeliveryMode::TriggerTurn);
                        child
                            .ensure_execution_capacity_for_turn_start(&control)
                            .await?;
                        control
                            .submit_loaded_communication(
                                &state,
                                &child,
                                pin,
                                communication,
                                AgentCommunicationContext {
                                    kind: AgentCommunicationKind::Followup,
                                    sender_thread_id: parent_id,
                                    source_tool_call_id: None,
                                },
                                options,
                            )
                            .await
                            .map(drop)
                    } => result,
                }
            })
        };
        Ok((child_id, Box::new(dispatch)))
    }
}
