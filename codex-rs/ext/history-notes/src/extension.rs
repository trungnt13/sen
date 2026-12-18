//! Install local history and notes only for explicitly enabled sessions.
use crate::backend::LocalBackend;
use crate::notes::Notes;
use crate::tools::Executor;
use crate::tools::history_notes_tools;
use codex_core::HistoryNotesAvailable;
use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_extension_api::ConfigContributor;
use codex_extension_api::ContentItemKind;
use codex_extension_api::ContextContributor;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::PromptFragment;
use codex_extension_api::PromptSlot;
use codex_extension_api::ThreadLifecycleContributor;
use codex_extension_api::ThreadStartInput;
use codex_extension_api::ToolContributor;
use codex_protocol::AgentPath;
use codex_protocol::SessionId;
use codex_protocol::ThreadId;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Weak;
use tokio::sync::Mutex;

struct HistoryNotesExtension {
    sqlite: codex_state::SqliteConfig,
    persistent: tokio::sync::OnceCell<Arc<Notes>>,
    manager: Weak<ThreadManager>,
    ephemeral: Mutex<HashMap<SessionId, Weak<Notes>>>,
}

impl ThreadLifecycleContributor<Config> for HistoryNotesExtension {
    fn on_thread_start<'a>(
        &'a self,
        input: ThreadStartInput<'a, Config>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            if !input
                .config
                .token_budget
                .as_ref()
                .is_some_and(|budget| budget.use_history_notes_extension)
            {
                return;
            }
            let (Ok(session), Ok(thread)) = (
                SessionId::from_string(input.session_store.level_id()),
                ThreadId::from_string(input.thread_store.level_id()),
            ) else {
                return;
            };
            let agent = input
                .session_source
                .get_agent_path()
                .unwrap_or_else(AgentPath::root);
            let ephemeral = input.config.ephemeral
                || !input.persistent_thread_state_available
                || !self.manager.upgrade().is_some_and(|manager| {
                    manager
                        .thread_store()
                        .as_any()
                        .is::<codex_thread_store::LocalThreadStore>()
                });
            let sqlite = &self.sqlite;
            let notes = if ephemeral {
                let mut sessions = self.ephemeral.lock().await;
                sessions.retain(|_, notes| notes.strong_count() > 0);
                if let Some(notes) = sessions.get(&session).and_then(Weak::upgrade) {
                    Ok(notes)
                } else {
                    Notes::open(sqlite, /*ephemeral*/ true).await.map(|notes| {
                        let notes = Arc::new(notes);
                        sessions.insert(session, Arc::downgrade(&notes));
                        notes
                    })
                }
            } else {
                self.persistent
                    .get_or_try_init(|| async {
                        Notes::open(sqlite, /*ephemeral*/ false).await.map(Arc::new)
                    })
                    .await
                    .cloned()
            };
            let notes = match notes {
                Ok(notes) => notes,
                Err(error) => {
                    tracing::warn!(%error, "Local notes unavailable; keeping summary compaction");
                    return;
                }
            };
            input.thread_store.insert(LocalBackend {
                manager: self.manager.clone(),
                notes,
                session,
                thread,
                agent,
            });
            if !ephemeral {
                input.thread_store.insert(HistoryNotesAvailable);
            }
        })
    }
}

impl ConfigContributor<Config> for HistoryNotesExtension {
    fn on_config_changed(
        &self,
        _session: &ExtensionData,
        thread: &ExtensionData,
        _previous: &Config,
        config: &Config,
    ) {
        if !config
            .token_budget
            .as_ref()
            .is_some_and(|budget| budget.use_history_notes_extension)
        {
            thread.remove::<HistoryNotesAvailable>();
            thread.remove::<LocalBackend>();
        }
    }
}

impl ContextContributor for HistoryNotesExtension {
    fn contribute_thread_context<'a>(
        &'a self,
        _session_store: &'a ExtensionData,
        thread_store: &'a ExtensionData,
        _step_store: &'a ExtensionData,
    ) -> ExtensionFuture<'a, Vec<PromptFragment>> {
        Box::pin(async move {
            let Some(backend) = thread_store.get::<LocalBackend>() else {
                return Vec::new();
            };
            let Ok(text) = backend
                .notes
                .hint(backend.session, backend.thread, &backend.agent)
                .await
            else {
                return Vec::new();
            };
            if text.is_empty() || text.len() > 4000 {
                return Vec::new();
            }
            vec![PromptFragment::tool(
                PromptSlot::ContextWindow,
                text,
                ContentItemKind("notes.thread_hint".to_string()),
                crate::requests::NOTES.name.to_string(),
            )]
        })
    }
}

impl ToolContributor for HistoryNotesExtension {
    fn tools(&self, _session: &ExtensionData, thread: &ExtensionData) -> Vec<Executor> {
        history_notes_tools(thread.get::<LocalBackend>().as_deref(), /*step*/ None)
    }
    fn tools_for_step(
        &self,
        _session: &ExtensionData,
        thread: &ExtensionData,
        step: &ExtensionData,
    ) -> Vec<Executor> {
        history_notes_tools(thread.get::<LocalBackend>().as_deref(), Some(step))
    }
}

/// Installs session-scoped local history and notes without retaining the host.
pub fn install(
    registry: &mut ExtensionRegistryBuilder<Config>,
    manager: Weak<ThreadManager>,
    sqlite: codex_state::SqliteConfig,
) {
    let contributor = Arc::new(HistoryNotesExtension {
        manager,
        sqlite,
        persistent: Default::default(),
        ephemeral: Mutex::default(),
    });
    registry.thread_lifecycle_contributor(contributor.clone());
    registry.config_contributor(contributor.clone());
    registry.prompt_contributor(contributor.clone());
    registry.tool_contributor(contributor);
}
