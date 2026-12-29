//! Install local history and notes only for explicitly enabled sessions.
use crate::backend::LocalBackend;
use crate::notes::Notes;
use crate::tools::Executor;
use crate::tools::history_notes_tools;
use codex_core::HistoryNotesAvailable;
use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_core::config::HistoryNotesConfig;
use codex_core::config::RecentNotes;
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

/// Reads the choices captured by one step, so a config change cannot affect a running step.
fn selection(step: &ExtensionData) -> HistoryNotesConfig {
    step.get::<HistoryNotesConfig>()
        .map(|selection| *selection)
        .unwrap_or_default()
}

impl ThreadLifecycleContributor<Config> for HistoryNotesExtension {
    fn on_thread_start<'a>(
        &'a self,
        input: ThreadStartInput<'a, Config>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            if !input.config.history_notes().enabled() {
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
            let writes = Arc::new(Mutex::new(()));
            if !ephemeral {
                let notes = Arc::clone(&notes);
                input.thread_store.insert(HistoryNotesAvailable {
                    writes: Arc::clone(&writes),
                    latest_write: Box::new(move || {
                        let notes = Arc::clone(&notes);
                        Box::pin(async move { notes.latest_write(thread).await })
                    }),
                });
            }
            input.thread_store.insert(LocalBackend {
                manager: self.manager.clone(),
                notes,
                writes,
                session,
                thread,
                agent,
            });
        })
    }
}

impl ContextContributor for HistoryNotesExtension {
    fn contribute_thread_context<'a>(
        &'a self,
        _session_store: &'a ExtensionData,
        thread_store: &'a ExtensionData,
        step_store: &'a ExtensionData,
    ) -> ExtensionFuture<'a, Vec<PromptFragment>> {
        Box::pin(async move {
            let Some(backend) = thread_store.get::<LocalBackend>() else {
                return Vec::new();
            };
            let include_text = match selection(step_store).recent_notes {
                RecentNotes::None => return Vec::new(),
                RecentNotes::Names => false,
                RecentNotes::Content => true,
            };
            let Ok(text) = backend
                .notes
                .hint(
                    backend.session,
                    backend.thread,
                    &backend.agent,
                    include_text,
                )
                .await
            else {
                return Vec::new();
            };
            if text.is_empty() {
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
    fn tools_for_step(
        &self,
        _session: &ExtensionData,
        thread: &ExtensionData,
        step: &ExtensionData,
    ) -> Vec<Executor> {
        let Some(backend) = thread.get::<LocalBackend>() else {
            return Vec::new();
        };
        history_notes_tools(backend.as_ref(), selection(step), step)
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
    registry.prompt_contributor(contributor.clone());
    registry.tool_contributor(contributor);
}
