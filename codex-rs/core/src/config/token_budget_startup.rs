//! Resolve local history and notes choices against the token budget and preserve startup preferences.
//! Children restore these preferences before applying their own model's defaults,
//! even when they copy the parent's history.

use super::Config;
use super::ConstraintResult;
use super::NotesToolConfig;
use super::RecentNotes;
use super::TokenBudgetConfig;
use codex_features::Feature;

/// Token-budget preferences before a session applies experimental or model-owned activation.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenBudgetStartupConfig {
    enabled: bool,
    token_budget: Option<TokenBudgetConfig>,
}

/// The selection shared by tool registration, window hints and local recovery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HistoryNotesConfig {
    pub history: bool,
    pub notes: bool,
    pub recent_notes: RecentNotes,
}

impl HistoryNotesConfig {
    pub fn enabled(&self) -> bool {
        self.history || self.notes || self.recent_notes != RecentNotes::None
    }

    /// A reset without a summary needs notes to save a checkpoint and history to recover the rest.
    pub(crate) fn supports_reset(&self) -> bool {
        self.history && self.notes
    }
}

impl Config {
    /// Isolated sessions opt out of both inherited tools and automatic preloading.
    pub fn disable_history_notes(&mut self) {
        self.tool_registry.history = Some(false);
        self.tool_registry.notes = NotesToolConfig {
            enabled: Some(false),
            recent: Some(RecentNotes::None),
        };
    }

    pub fn history_notes(&self) -> HistoryNotesConfig {
        let default = self
            .token_budget
            .as_ref()
            .is_some_and(|budget| budget.use_history_notes_extension);
        let tools = &self.tool_registry;
        let notes = tools.notes.enabled.unwrap_or(default);
        HistoryNotesConfig {
            history: tools.history.unwrap_or(default),
            notes,
            // Unlike upstream, preload note text only on request to keep each window small.
            recent_notes: tools.notes.recent.unwrap_or(if notes {
                RecentNotes::Names
            } else {
                RecentNotes::None
            }),
        }
    }

    /// Captures configured preferences, removing any inherited startup activation first.
    pub(crate) fn prepare_token_budget_for_startup(&mut self) -> ConstraintResult<()> {
        if let Some(snapshot) = self.token_budget_startup_config.as_ref() {
            self.features
                .set_enabled(Feature::TokenBudget, snapshot.enabled)?;
            self.token_budget = snapshot.token_budget.clone();
        }
        self.token_budget_startup_config = Some(TokenBudgetStartupConfig {
            enabled: self.features.enabled(Feature::TokenBudget),
            token_budget: self.token_budget.clone(),
        });
        Ok(())
    }
}
