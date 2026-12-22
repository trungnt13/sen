//! Owner inspection of a loaded thread. Read applied state and original records,
//! never reconstruct prompts from today's files or feed inspection back to the model.

use super::*;
use codex_app_server_protocol::ContextAuditSection as Section;
use codex_app_server_protocol::ThreadContextAuditParams;
use codex_app_server_protocol::ThreadContextAuditResponse as Response;
use codex_protocol::models::ContentItem;
use codex_protocol::openai_models::NativeRuntime;
use codex_rollout::ContextTransitionKind;
use codex_rollout::RolloutLine;
use codex_thread_store::AuditCheckpoint;
use codex_thread_store::MementoHistoryRecord;
use std::hash::DefaultHasher;
use std::hash::Hash;
use std::hash::Hasher;

mod board;

const PAGE_BYTES: usize = 24 * 1024;

// Bound the response even for a single long note. A cursor names a rendered
// prefix, not merely an offset: never splice together different revisions.
#[derive(Clone, Default)]
struct Page {
    skip: usize,
    text: String,
    full: bool,
    prefix: DefaultHasher,
    expected: Option<u64>,
}

impl Page {
    fn push(&mut self, text: &str) {
        if self.full {
            return;
        }
        if self.skip == 0 && PAGE_BYTES - self.text.len() < 4 {
            self.full = true;
            return;
        }
        text.hash(&mut self.prefix);
        let len = text.len() + 1;
        if self.skip >= len {
            self.skip -= len;
            if self.skip == 0 && self.expected == Some(self.prefix.finish()) {
                self.expected = None;
            }
            return;
        }
        if self.skip > 0 && self.expected == Some(self.prefix.finish()) {
            self.expected = None;
        }
        let part = &text[text.ceil_char_boundary(self.skip)..];
        self.skip = 0;
        let n = part.floor_char_boundary((PAGE_BYTES - self.text.len()).min(part.len()));
        self.text.push_str(&part[..n]);
        if n < part.len() || self.text.len() == PAGE_BYTES {
            self.full = true;
        } else {
            self.text.push('\n');
        }
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Cursor {
    offset: usize,
    source: Option<String>,
    prefix: Option<u64>,
}

impl ThreadRequestProcessor {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn thread_context_audit(
        &self,
        params: ThreadContextAuditParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let (id, thread) = self.load_thread(&params.thread_id).await?;
        let cursor: Cursor = params
            .cursor
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| invalid_params("invalid audit cursor"))?
            .unwrap_or_default();
        let mut page = Page {
            skip: cursor.offset,
            expected: cursor.prefix,
            ..Page::default()
        };
        (id, params.section as u8, &cursor.source).hash(&mut page.prefix);
        let mut response = Response::default();
        let mut next = None;
        match params.section {
            Section::Board => {
                next = board::read(&thread, id, cursor.source.as_deref(), &mut page).await?;
            }
            Section::Memento if let Some(after) = &cursor.source => {
                match codex_history_notes_extension::audit_note(
                    thread.thread_extension_data(),
                    after,
                )
                .await
                {
                    Ok(Some((path, updated, body))) => {
                        page.push(&format!(
                            "Current note · {path} · updated {}",
                            chrono::DateTime::from_timestamp_micros(updated)
                                .map_or_else(|| "?".into(), |t| t.to_rfc3339())
                        ));
                        page.push(&body);
                        next = Some(path);
                    }
                    Ok(None) => page.push("No further saved notes."),
                    Err(error) => page.push(&error),
                }
            }
            section => {
                let snapshot = thread.config_snapshot().await;
                let agent = snapshot
                    .session_source
                    .get_agent_path()
                    .unwrap_or_else(codex_protocol::AgentPath::root);
                if section != Section::Counts {
                    page.push(&format!(
                        "{agent} · {id}\nSelected: {} · {}\n",
                        snapshot.model, snapshot.model_provider_id
                    ));
                }
                if section == Section::Instructions {
                    let (base, applied) = thread.applied_instructions().await;
                    page.push(
                        "Applied by SEN · provider receipt and internal instructions unavailable",
                    );
                    for path in thread.instruction_sources().await {
                        page.push(&path.to_string());
                    }
                    page.push("\nUser, thread and project instructions");
                    page.push(applied.as_deref().unwrap_or("None loaded"));
                    if let Some(developer) = thread.config().await.developer_instructions.as_deref()
                    {
                        page.push("\nConfigured developer instructions");
                        page.push(developer);
                    }
                    page.push("\nBase instructions");
                    page.push(&base);
                    page.push("\nRecorded developer and system messages");
                }
                if section == Section::Memento {
                    page.push("Recorded operations · current files follow the timeline");
                    next = Some(String::new());
                }
                if section == Section::Context {
                    page.push("SEN transitions · C counts confirmed writes to checkpoint or checkpoint.md. Other filenames leave intent unknown. Provider-internal changes may not be visible.");
                }
                let previous = (section == Section::Counts)
                    .then(|| thread.thread_extension_data().get::<AuditCache>())
                    .flatten();
                let audit = Audit {
                    section,
                    page: page.clone(),
                    agent: agent.to_string(),
                    state: State::default(),
                };
                if let Some(store) = self
                    .local_store()
                    .filter(|_| !snapshot.ephemeral && thread.rollout_path().is_some())
                {
                    let scan = store
                        .scan_context_audit(
                            id,
                            previous.as_ref().map(|cache| cache.0.clone()),
                            audit,
                            move |audit, record| match record {
                                MementoHistoryRecord::Resume => {
                                    if let Some(cache) = &previous {
                                        audit.state = cache.1.clone();
                                    }
                                }
                                MementoHistoryRecord::Window(window)
                                    if matches!(section, Section::Context | Section::Memento) =>
                                {
                                    audit.page.push(&format!("\nWindow {window}"));
                                }
                                _ => {}
                            },
                            Audit::observe,
                        )
                        .await;
                    match scan {
                        Ok((mut result, checkpoint)) => {
                            result.finish(&mut response, &snapshot.model);
                            // Correlation is reconstructed on explicit inspection, never retained in the count cache.
                            result.state.saved.clear();
                            result.state.awaiting_read.clear();
                            if let Some(checkpoint) = checkpoint {
                                thread
                                    .thread_extension_data()
                                    .insert(AuditCache(checkpoint, result.state));
                            }
                            page = result.page;
                        }
                        Err(err) => {
                            if section != Section::Counts {
                                page.push(&format!("Recorded context unavailable: {err}"));
                            }
                        }
                    }
                } else if section != Section::Counts {
                    page.push("Durable history unavailable for this thread.");
                }
            }
        }
        if page.expected.is_some() {
            return Err(invalid_params(
                "Records changed. Reopen this audit section.",
            ));
        }
        let continuation = if page.full {
            Some(Cursor {
                offset: cursor.offset.saturating_add(page.text.len()),
                source: cursor.source,
                prefix: Some(page.prefix.finish()),
            })
        } else {
            next.map(|source| Cursor {
                offset: 0,
                source: Some(source),
                prefix: None,
            })
        };
        response.next_cursor = continuation
            .map(|c| serde_json::to_string(&c))
            .transpose()
            .map_err(|err| internal_error(err.to_string()))?;
        if !page.text.is_empty() {
            response.data.push(page.text);
        }
        Ok(Some(response.into()))
    }
}

// No bodies are cached. Only a store-validated Resume may seed the next count.
struct AuditCache(AuditCheckpoint, State);

#[derive(Clone, Default)]
struct State {
    checkpoints: u64,
    resets: u64,
    summaries: u64,
    legacy: bool,
    native: bool,
    pending: HashMap<String, String>,
    ambiguous: bool,
    saved: std::collections::BTreeSet<String>,
    awaiting_read: std::collections::BTreeSet<String>,
}

struct Audit {
    section: Section,
    agent: String,
    page: Page,
    state: State,
}

impl Audit {
    fn observe(&mut self, line: &RolloutLine) {
        let time = &line.timestamp;
        let context = self.section == Section::Context;
        let state = &mut self.state;
        match &line.item {
            RolloutItem::EventMsg {
                event: EventMsg::ThreadSettingsApplied(event),
                ..
            } => {
                let settings = &event.thread_settings;
                state.native |= NativeRuntime::for_model(&settings.model).is_some();
                if context {
                    self.page.push(&format!(
                        "{time} · Settings · {} · {}",
                        settings.model, settings.model_provider_id
                    ));
                }
            }
            RolloutItem::TurnContext(turn) => {
                state.native |= NativeRuntime::for_model(&turn.model).is_some();
                if context {
                    self.page.push(&format!(
                        "{time} · Turn {} · {}",
                        turn.turn_id.as_deref().unwrap_or("?"),
                        turn.model
                    ));
                }
            }
            RolloutItem::Compacted(item) => {
                let transition = item.context_transition().unwrap_or_default();
                if context {
                    let outcome = match transition.kind {
                        ContextTransitionKind::Reset => "Context reset · Memento",
                        ContextTransitionKind::Summary => "Context summarized",
                        ContextTransitionKind::Audio => "Audio evicted",
                        ContextTransitionKind::Unknown => "Unclassified compaction",
                    };
                    self.page
                        .push(&format!("{time} · {outcome} · {:?}", transition.actor));
                    if !state.awaiting_read.is_empty() {
                        self.page
                            .push("No matching note read recorded before this transition.");
                    }
                }
                state.awaiting_read.clear();
                match transition.kind {
                    ContextTransitionKind::Reset => {
                        state.resets += 1;
                        state.awaiting_read = std::mem::take(&mut state.saved);
                        if context && state.awaiting_read.is_empty() {
                            self.page
                                .push("No note save recorded in the preceding window.");
                        }
                    }
                    ContextTransitionKind::Summary => state.summaries += 1,
                    ContextTransitionKind::Unknown => state.legacy = true,
                    ContextTransitionKind::Audio => {}
                }
                state.saved.clear();
                state.pending.clear();
            }
            RolloutItem::ResponseItem(record) => match record.item.as_ref() {
                ResponseItem::Message { role, content, .. }
                    if self.section == Section::Instructions
                        && matches!(role.as_str(), "developer" | "system") =>
                {
                    self.page.push(&format!("\n{time} · {role}"));
                    for part in content.iter() {
                        if let ContentItem::InputText { text }
                        | ContentItem::OutputText { text, .. } = part
                        {
                            self.page.push(text);
                        }
                    }
                }
                ResponseItem::FunctionCall {
                    namespace: Some(ns),
                    name,
                    arguments,
                    call_id,
                    ..
                } if matches!(ns.as_str(), "memo" | "recall") => {
                    if self.section == Section::Counts
                        && !(ns == "memo"
                            && matches!(name.as_str(), "write_file" | "append_to_file"))
                    {
                        return;
                    }
                    let op = format!("{ns}.{name}");
                    if self.section == Section::Memento {
                        self.page.push(&format!("{time} · {op} · {call_id}"));
                        self.page.push(arguments);
                    }
                    state.pending.insert(call_id.clone(), op);
                }
                ResponseItem::FunctionCallOutput {
                    call_id: Some(id),
                    output,
                    ..
                } => {
                    let Some(op) = state.pending.remove(id) else {
                        return;
                    };
                    if !context
                        && self.section != Section::Memento
                        && !matches!(op.as_str(), "memo.write_file" | "memo.append_to_file")
                    {
                        return;
                    }
                    let text = output.body.to_text().unwrap_or_default();
                    if self.section == Section::Memento {
                        self.page.push(&format!("{time} · Result · {id}"));
                        self.page.push(&text);
                    }
                    // Success isn't serialized on tool outputs. Only the matching
                    // backend receipt establishes a completed write or read.
                    let Ok(result) = serde_json::from_str::<serde_json::Value>(&text) else {
                        return;
                    };
                    let path = result["path"].as_str().unwrap_or_default();
                    if matches!(op.as_str(), "memo.write_file" | "memo.append_to_file")
                        && let Some(file) = super::context_activity::note_file(path, &self.agent)
                    {
                        let named = super::context_activity::checkpoint(file);
                        let label = if named && op == "memo.write_file" {
                            state.checkpoints += 1;
                            "Checkpoint saved"
                        } else {
                            state.ambiguous |= !named;
                            "Note updated"
                        };
                        if context {
                            state.saved.insert(path.to_owned());
                            state.awaiting_read.remove(path);
                            self.page.push(&format!("{time} · {label} · {path}"));
                        }
                    } else if op == "memo.read_file"
                        && result["text"].as_str().is_some_and(|v| !v.is_empty())
                        && context
                    {
                        let label = if state.awaiting_read.remove(path) {
                            "Read after reset"
                        } else {
                            "Note read"
                        };
                        self.page.push(&format!("{time} · {label} · {path}"));
                    } else if context && op.starts_with("recall.") {
                        self.page.push(&format!("{time} · History result · {op}"));
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn finish(&mut self, response: &mut Response, model: &str) {
        let state = &self.state;
        let native = state.native || NativeRuntime::for_model(model).is_some();
        if !native {
            response.checkpoints = (!state.ambiguous).then_some(state.checkpoints);
            if !state.legacy {
                response.resets = Some(state.resets);
                response.summaries = Some(state.summaries);
            }
        }
        if self.section == Section::Context {
            if !state.awaiting_read.is_empty() {
                self.page.push("No matching note read recorded yet.");
            }
            if state.ambiguous {
                self.page
                    .push("Other note saves recorded · checkpoint intent unknown.");
            }
            if native || state.legacy {
                self.page.push("Incomplete coverage · provider-managed or unclassified records. Totals unavailable.");
            }
            self.page.push(&format!(
                "\nRecorded · named saves {} · resets {} · summaries {}",
                state.checkpoints, state.resets, state.summaries
            ));
        }
    }
}
