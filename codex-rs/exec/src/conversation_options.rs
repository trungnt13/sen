//! Conversation settings shared by the headless exec and review commands.

use crate::Cli;
use codex_config::TomlValue;
use codex_protocol::openai_models::ReasoningEffort;
use codex_utils_cli::ConversationFlag;

#[derive(clap::Args, Debug, Default)]
pub struct ConversationOptions {
    /// Set the reasoning summary in local exec and review. On resume, replaces the saved summary.
    #[arg(long, global = true, value_parser = ["auto", "concise", "detailed", "none"])]
    pub(crate) reasoning_summary: Option<String>,

    /// Set response detail for supported models in local exec and review.
    #[arg(long, global = true, value_parser = ["low", "medium", "high"])]
    verbosity: Option<String>,

    /// Reasoning effort for the conversation (for example, high).
    #[arg(long, value_name = "LEVEL", global = true)]
    pub(crate) effort: Option<ReasoningEffort>,
}

impl Cli {
    fn apply_local_value(
        &mut self,
        option: ConversationFlag,
        value: Option<String>,
    ) -> anyhow::Result<()> {
        let flag = option.usage;
        if self.remote.is_some() {
            anyhow::ensure!(value.is_none(), "{flag} requires local exec or review");
            return Ok(());
        }
        // A promptless fork saves conversation settings but never starts a turn.
        if option == ConversationFlag::VERBOSITY
            && let Some(crate::Command::Fork(args)) = &self.command
            && args.prompt.is_none()
            && self.prompt.is_none()
        {
            anyhow::ensure!(value.is_none(), "{flag} requires a prompt when forking");
            return Ok(());
        }
        option.apply(&mut self.config_overrides, value.map(TomlValue::String));
        Ok(())
    }

    pub(crate) fn apply_conversation_options(&mut self) -> anyhow::Result<()> {
        self.apply_local_value(
            ConversationFlag::VERBOSITY,
            self.conversation.verbosity.clone(),
        )?;
        self.apply_local_value(
            ConversationFlag::REASONING_SUMMARY,
            self.conversation.reasoning_summary.clone(),
        )?;
        let flag = ConversationFlag::EFFORT;
        if self.conversation.effort.is_some() {
            // Remote exec validates each value, so replace even shadowed legacy entries.
            self.config_overrides.raw_overrides.retain(|s| {
                s.split_once('=')
                    .is_none_or(|(key, _)| key.trim() != flag.key)
            });
        }
        flag.apply(
            &mut self.config_overrides,
            self.conversation
                .effort
                .as_ref()
                .map(|effort| TomlValue::String(effort.to_string())),
        );
        Ok(())
    }
}
