//! Owner inspection of a loaded thread. Read applied state and original records,
//! never reconstruct prompts from today's files or feed inspection back to the model.

use super::*;
use codex_app_server_protocol::ContextAuditSection as Section;
use codex_app_server_protocol::ThreadContextAuditParams;
use codex_app_server_protocol::ThreadContextAuditResponse as Response;
use codex_protocol::items::MemoActivity;
use codex_protocol::openai_models::NativeRuntime;
use codex_rollout::ContextCounts;
use codex_rollout::ContextTransitionKind;
use codex_rollout::RolloutLine;
use codex_thread_store::MementoHistoryRecord;
use std::collections::BTreeMap;
use std::hash::DefaultHasher;
use std::hash::Hash;
use std::hash::Hasher;

mod board;
mod instructions;

const PAGE_BYTES: usize = 24 * 1024;

// Keep each store's cursor. Only a split page needs a position within
// the rendered records: hash through the anchor, then resume inside it.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    source: Option<String>,
    split: Option<(u64, usize)>,
}

#[derive(Clone, Default)]
struct Page {
    text: String,
    prefix: DefaultHasher,
    resume: Option<(u64, usize)>,
    next: Option<(u64, usize)>,
}

impl Page {
    fn push(&mut self, text: &str) {
        if self.next.is_some() {
            return;
        }
        text.hash(&mut self.prefix);
        let mut start = 0;
        if let Some((anchor, offset)) = self.resume {
            if self.prefix.finish() != anchor || !text.is_char_boundary(offset) {
                return;
            }
            self.resume = None;
            start = offset;
        }
        let room = PAGE_BYTES - self.text.len();
        let end = text.floor_char_boundary(start + room.saturating_sub(1));
        self.text.push_str(&text[start..end]);
        if room == 0 || end < text.len() {
            self.next = Some((self.prefix.finish(), end));
        } else {
            self.text.push('\n');
        }
    }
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
            resume: cursor.split,
            ..Page::default()
        };
        (id, params.section as u8, &cursor.source).hash(&mut page.prefix);
        let mut response = Response::default();
        let mut next = None;
        match params.section {
            Section::Counts => {
                if thread.rollout_path().is_some() {
                    let counts = thread.context_counts().await;
                    set_counts(&mut response, counts);
                    if counts.legacy && response.resets.is_some() {
                        page.push("Confirmed activity only; excludes unclassified boundaries.");
                    }
                }
            }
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
                page.push(&format!(
                    "{agent} · {id}\nSelected: {} · {}\n",
                    snapshot.model, snapshot.model_provider_id
                ));
                if section == Section::Instructions {
                    instructions::read_current(&thread, &mut page).await;
                }
                if section == Section::Memento {
                    page.push("Recorded operations · current files follow the timeline");
                    next = Some(String::new());
                }
                if section == Section::Context {
                    page.push("SEN transitions · C counts writes and appends to checkpoint or checkpoint.md. * excludes unclassified boundaries. Other filenames leave intent unknown. Provider-internal changes may not be visible.");
                }
                let audit = Audit {
                    section,
                    page: page.clone(),
                    owner: id,
                    state: State::default(),
                };
                if let Some(store) = self
                    .local_store()
                    .filter(|_| !snapshot.ephemeral && thread.rollout_path().is_some())
                {
                    let scan = store
                        .scan_context_audit(
                            id,
                            audit,
                            move |audit, record| match record {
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
                        Ok(mut result) => {
                            if section == Section::Context {
                                result.finish(&mut response, &snapshot.model);
                            }
                            page = result.page;
                        }
                        Err(err) => page.push(&format!("Recorded context unavailable: {err}")),
                    }
                } else {
                    page.push("Durable history unavailable for this thread.");
                }
            }
        }
        if page.resume.is_some() {
            return Err(invalid_params(
                "Records changed. Reopen this audit section.",
            ));
        }
        let continuation = if page.next.is_some() {
            Some(Cursor {
                split: page.next,
                ..cursor
            })
        } else {
            next.map(|source| Cursor {
                source: Some(source),
                split: None,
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

fn set_counts(response: &mut Response, counts: ContextCounts) {
    if !counts.incomplete {
        response.checkpoints = (!counts.ambiguous).then_some(counts.checkpoints);
        if !counts.legacy || counts.has_activity() {
            response.resets = Some(counts.resets);
            response.summaries = Some(counts.summaries);
        }
    }
}

#[derive(Default)]
struct State {
    counts: ContextCounts,
    pending: HashMap<String, String>,
    saved: BTreeMap<String, MemoActivity>,
    awaiting_read: BTreeMap<String, MemoActivity>,
}

struct Audit {
    section: Section,
    owner: ThreadId,
    page: Page,
    state: State,
}

fn pending_reads(page: &mut Page, paths: &BTreeMap<String, MemoActivity>) {
    for (path, activity) in paths {
        let kind = if matches!(
            activity,
            MemoActivity::CheckpointSaved | MemoActivity::CheckpointAppended
        ) {
            "Checkpoint"
        } else {
            "Note"
        };
        page.push(&format!("{kind} · no matching read after reset · {path}"));
    }
}

impl Audit {
    fn observe(&mut self, line: &RolloutLine) {
        if self.section == Section::Instructions {
            instructions::observe(&mut self.page, line);
            return;
        }
        let time = &line.timestamp;
        let context = self.section == Section::Context;
        let state = &mut self.state;
        match &line.item {
            RolloutItem::EventMsg {
                event: EventMsg::ThreadSettingsApplied(event),
                ..
            } => {
                let settings = &event.thread_settings;
                state.counts.incomplete |= NativeRuntime::for_model(&settings.model).is_some();
                if context {
                    self.page.push(&format!(
                        "{time} · Settings · {} · {}",
                        settings.model, settings.model_provider_id
                    ));
                }
            }
            RolloutItem::TurnContext(turn) => {
                state.counts.incomplete |= NativeRuntime::for_model(&turn.model).is_some();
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
                    pending_reads(&mut self.page, &state.awaiting_read);
                }
                state.awaiting_read.clear();
                state.counts.transition(transition.kind);
                if context && transition.kind == ContextTransitionKind::Reset {
                    state.awaiting_read = std::mem::take(&mut state.saved);
                    if state.awaiting_read.is_empty() {
                        self.page
                            .push("No confirmed note save in the preceding window.");
                    }
                }
                state.saved.clear();
                state.pending.clear();
            }
            RolloutItem::ResponseItem(record) => {
                if context {
                    state.counts.record(self.owner, record);
                }
                let activity = record.memo_activity(self.owner);
                match record.item.as_ref() {
                    ResponseItem::FunctionCall {
                        namespace: Some(ns),
                        name,
                        arguments,
                        call_id,
                        ..
                    } if matches!(ns.as_str(), "memo" | "recall") => {
                        let op = format!("{ns}.{name}");
                        if self.section == Section::Memento {
                            self.page
                                .push(&format!("{time} · Request · {op} · {call_id}"));
                            self.page.push(arguments);
                        }
                        state.pending.insert(call_id.clone(), op);
                    }
                    ResponseItem::FunctionCallOutput {
                        call_id: Some(id),
                        output,
                        ..
                    } => {
                        let op = state.pending.remove(id);
                        if self.section == Section::Memento {
                            if op.is_some() || activity.is_some() {
                                let status = match activity {
                                    Some(MemoActivity::Requested) | None => {
                                        "Recorded result · execution unverified"
                                    }
                                    Some(_) => "Confirmed local result",
                                };
                                self.page.push(&format!("{time} · {status} · {id}"));
                                self.page.push(&output.body.to_text().unwrap_or_default());
                            }
                            return;
                        }
                        let Some(activity) = activity else {
                            if let Some(op) = op {
                                self.page.push(&format!(
                                    "{time} · Recorded result · {op} · execution unverified"
                                ));
                            }
                            return;
                        };
                        // Only the backend's receipt identifies a successful operation.
                        // The serialized body supplies a path for explicit inspection.
                        #[derive(serde::Deserialize)]
                        struct PathResult {
                            path: String,
                        }
                        let Some(PathResult { path }) = output
                            .text_content()
                            .and_then(|text| serde_json::from_str(text).ok())
                        else {
                            self.page
                                .push(&format!("{time} · {activity:?} · path unavailable"));
                            return;
                        };
                        let label = match activity {
                            MemoActivity::Requested => return,
                            MemoActivity::CheckpointSaved
                            | MemoActivity::CheckpointAppended
                            | MemoActivity::NoteUpdated => {
                                if state.awaiting_read.remove(&path).is_some() {
                                    self.page
                                        .push(&format!("Updated before a matching read · {path}"));
                                }
                                state.saved.insert(path.clone(), activity);
                                super::context_activity::note_label(activity)
                            }
                            MemoActivity::CheckpointRead | MemoActivity::NoteRead => {
                                if state.awaiting_read.remove(&path).is_some() {
                                    "Read after reset"
                                } else {
                                    "Note read"
                                }
                            }
                        };
                        self.page.push(&format!("{time} · {label} · {path}"));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn finish(&mut self, response: &mut Response, model: &str) {
        let mut counts = self.state.counts;
        counts.incomplete |= NativeRuntime::for_model(model).is_some();
        set_counts(response, counts);
        pending_reads(&mut self.page, &self.state.awaiting_read);
        if counts.ambiguous {
            self.page
                .push("Checkpoint total unknown · other filenames or older unverified writes.");
        }
        if counts.incomplete || counts.legacy {
            self.page
                .push("Incomplete coverage · provider-managed or unclassified records.");
        }
        self.page.push(&format!(
            "\nConfirmed · named writes {} · resets {} · summaries {}",
            counts.checkpoints, counts.resets, counts.summaries
        ));
    }
}
