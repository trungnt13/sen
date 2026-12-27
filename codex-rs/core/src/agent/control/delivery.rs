//! Converts agent messages into attributed input while preserving their wake mode.

use crate::agent::types::AgentMessage;
use crate::agent::types::MessageDeliveryMode;
use crate::context::ContextualUserFragment;
use crate::context::InterAgentMessage;
use crate::context::InterAgentMessageType;
use codex_protocol::AgentPath;
use codex_protocol::protocol::InterAgentCommunication;

impl AgentMessage {
    pub(crate) fn into_communication(
        self,
        author: AgentPath,
        recipient: AgentPath,
        mode: MessageDeliveryMode,
    ) -> InterAgentCommunication {
        let (trigger_turn, message_type) = match mode {
            MessageDeliveryMode::QueueOnly => (false, InterAgentMessageType::Message),
            MessageDeliveryMode::WakeWorker => {
                (!recipient.is_root(), InterAgentMessageType::Message)
            }
            MessageDeliveryMode::TriggerTurn => (true, InterAgentMessageType::NewTask),
        };
        match self {
            Self::Encrypted(message) => InterAgentCommunication::new_encrypted(
                author,
                recipient,
                Vec::new(),
                message,
                trigger_turn,
            ),
            Self::Plaintext(message) => {
                let content = InterAgentMessage::new(
                    message_type,
                    recipient.clone(),
                    author.clone(),
                    message,
                )
                .render()
                .into_text()
                .unwrap_or_default();
                InterAgentCommunication::new(author, recipient, Vec::new(), content, trigger_turn)
            }
        }
    }
}

impl super::LocalAgentControl {
    /// Only complete, locally authored text is evidence. Never present an excerpt as verbatim.
    pub(super) async fn attach_parent_user_messages(
        &self,
        caller: codex_protocol::ThreadId,
        config: &crate::config::Config,
        role: Option<&str>,
        communication: &mut InterAgentCommunication,
    ) {
        if !communication.author.is_root()
            || role
                .and_then(|name| config.agent_roles.get(name))
                .and_then(|role| role.include_parent_user_messages)
                != Some(true)
            || communication.encrypted_content.is_some()
        {
            return;
        }

        communication
            .content
            .push_str("\n\nParent user messages (SEN snapshot, oldest first):");
        if let Ok(state) = self.runtime.upgrade()
            && let Ok(parent) = state.get_thread(caller).await
        {
            let history = parent.session.clone_history().await;
            if let Some(warning) =
                crate::handoff::append_parent_user_messages(&history, &mut communication.content)
            {
                parent
                    .session
                    .emit_instruction_warnings(vec![format!(
                        "{}: {warning}",
                        communication.recipient
                    )])
                    .await;
            }
        } else {
            communication
                .content
                .push_str("\nWARNING: Parent user history is unavailable.");
        }
    }
}
