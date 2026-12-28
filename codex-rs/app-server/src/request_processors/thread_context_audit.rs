//! Owner inspection of a loaded thread. Read applied state and original records,
//! never reconstruct prompts from today's files or feed inspection back to the model.

use super::*;
use codex_app_server_protocol::ContextAuditSection as Section;
use codex_app_server_protocol::ThreadContextAuditParams;
use codex_app_server_protocol::ThreadContextAuditResponse as Response;
use codex_protocol::items::MemoActivity;
use codex_protocol::items::MemoNote;
use codex_rollout::ContextCounts;
use codex_rollout::ContextTransitionKind;
use codex_rollout::RolloutLine;
use codex_thread_store::MementoHistoryRecord as Record;
use codex_thread_store::MementoScan;
use std::collections::BTreeSet;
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
        let section = params.section;
        let mut response = Response::default();
        if section == Section::Counts {
            if thread.rollout_path().is_some() {
                let counts = thread.context_counts().await;
                set_counts(&mut response, counts);
                if counts.legacy && response.resets.is_some() {
                    response
                        .data
                        .push("Confirmed activity only; excludes unclassified boundaries.".into());
                }
            }
            return Ok(Some(response.into()));
        }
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
        (id, section as u8, &cursor.source).hash(&mut page.prefix);
        let source = cursor.source.as_deref();
        let next = match section {
            Section::Board => board::read(&thread, id, source, &mut page).await?,
            Section::Memento if let Some(after) = source => {
                let data = thread.thread_extension_data();
                let note = codex_history_notes_extension::audit_note(data, after)
                    .await
                    .map_err(internal_error)?;
                if let Some((path, updated, body)) = note {
                    let time = chrono::DateTime::from_timestamp_micros(updated)
                        .map_or_else(|| "?".into(), |t| t.to_rfc3339());
                    page.push(&format!("Current note · {path} · updated {time}"));
                    page.push(&body);
                    Some(path)
                } else {
                    page.push("No further saved notes.");
                    None
                }
            }
            Section::Context | Section::Memento | Section::Instructions => {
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
                }
                if section == Section::Context {
                    page.push("SEN transitions only · N shows confirmed note writes and appends / nonempty reads. * excludes unclassified boundaries. Provider-internal changes are not counted.");
                }
                let store = self
                    .local_store()
                    .filter(|_| !snapshot.ephemeral && thread.rollout_path().is_some());
                if let Some(store) = store {
                    let history = History {
                        page: page.clone(),
                        ..History::default()
                    };
                    let visit = move |h: &mut History, record: Record<'_>| match record {
                        Record::Window(window) if section != Section::Instructions => {
                            h.page.push(&format!("\nWindow {window}"))
                        }
                        Record::Original(line) => h.observe(section, id, line),
                        _ => {}
                    };
                    match store
                        .scan_memento_history(id, MementoScan::Inspect, history, visit)
                        .await
                    {
                        Ok((mut history, _)) => {
                            if section == Section::Context {
                                history.report_unread();
                                set_counts(&mut response, history.counts);
                                let counts = history.counts;
                                if counts.ambiguous {
                                    history.page.push(
                                        "Note write total unknown · older unverified writes.",
                                    );
                                }
                                if counts.legacy {
                                    history
                                        .page
                                        .push("Incomplete coverage · unclassified records.");
                                }
                                history.page.push(&format!(
                                    "\nConfirmed · note writes {} · note reads {} · resets {} · summaries {}",
                                    counts.note_writes, counts.note_reads, counts.resets, counts.summaries
                                ));
                            }
                            page = history.page;
                        }
                        Err(err) => page.push(&format!("Recorded context unavailable: {err}")),
                    }
                } else {
                    page.push("Durable history unavailable for this thread.");
                }
                (section == Section::Memento).then(String::new)
            }
            Section::Counts => unreachable!(),
        };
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
        response.note_writes = (!counts.ambiguous).then_some(counts.note_writes);
        response.note_reads = (!counts.reads_unknown).then_some(counts.note_reads);
        if !counts.legacy || counts.has_activity() {
            response.resets = Some(counts.resets);
            response.summaries = Some(counts.summaries);
        }
    }
}

// Fold original records in order. Never follow replacement histories, which can
// repeat an operation. Correlation is per path and only spans the next window.
#[derive(Default)]
struct History {
    page: Page,
    counts: ContextCounts,
    pending: HashMap<String, String>,
    saved: BTreeSet<String>,
    unread: BTreeSet<String>,
}

impl History {
    fn report_unread(&mut self) {
        for path in std::mem::take(&mut self.unread) {
            self.page
                .push(&format!("Note · no matching read after reset · {path}"));
        }
    }

    fn observe(&mut self, section: Section, owner: ThreadId, line: &RolloutLine) {
        if section == Section::Instructions {
            return instructions::observe(&mut self.page, line);
        }
        let time = &line.timestamp;
        let context = section == Section::Context;
        match &line.item {
            RolloutItem::EventMsg {
                event: EventMsg::ThreadSettingsApplied(event),
                ..
            } if context => {
                let settings = &event.thread_settings;
                self.page.push(&format!(
                    "{time} · Settings · {} · {}",
                    settings.model, settings.model_provider_id
                ));
            }
            RolloutItem::TurnContext(turn) if context => {
                self.page.push(&format!(
                    "{time} · Turn {} · {}",
                    turn.turn_id.as_deref().unwrap_or("?"),
                    turn.model
                ));
            }
            RolloutItem::Compacted(item) => {
                self.pending.clear();
                if !context {
                    return;
                }
                let transition = item.context_transition().unwrap_or_default();
                self.counts.transition(transition.kind);
                let outcome = match transition.kind {
                    ContextTransitionKind::Reset => "Context reset · Memento",
                    ContextTransitionKind::Summary => "Context summarized",
                    ContextTransitionKind::Audio => "Audio evicted",
                    ContextTransitionKind::Unknown => "Unclassified compaction",
                };
                self.page
                    .push(&format!("{time} · {outcome} · {:?}", transition.actor));
                self.report_unread();
                if transition.kind == ContextTransitionKind::Reset {
                    self.unread = std::mem::take(&mut self.saved);
                    if self.unread.is_empty() {
                        self.page
                            .push("No confirmed note save in the preceding window.");
                    }
                } else {
                    self.saved.clear();
                }
            }
            RolloutItem::ResponseItem(record) => {
                if context {
                    self.counts.record(owner, record);
                }
                for receipt in record.memo_receipts(owner) {
                    let path = receipt.note.as_ref().map(|note| note.path.as_str());
                    if context {
                        self.note(time, receipt.record.activity, path);
                    } else {
                        self.page.push(&format!(
                            "{time} · Confirmed nested {:?} · {} · {}",
                            receipt.record.activity,
                            receipt.call_id,
                            path.unwrap_or("path unavailable"),
                        ));
                    }
                }
                let activity = record.memo_activity(owner);
                match record.item.as_ref() {
                    ResponseItem::FunctionCall {
                        namespace: Some(ns),
                        name,
                        arguments,
                        call_id,
                        ..
                    } if matches!(ns.as_str(), "memo" | "recall") => {
                        let op = format!("{ns}.{name}");
                        if !context {
                            self.page
                                .push(&format!("{time} · Request · {op} · {call_id}"));
                            self.page.push(arguments);
                        }
                        self.pending.insert(call_id.clone(), op);
                    }
                    ResponseItem::FunctionCallOutput {
                        call_id: Some(id),
                        output,
                        ..
                    } => {
                        let op = self.pending.remove(id);
                        if let Some(activity) = activity.filter(|a| *a != MemoActivity::Requested) {
                            if context {
                                let note: Option<MemoNote> = output
                                    .text_content()
                                    .and_then(|text| serde_json::from_str(text).ok());
                                return self.note(
                                    time,
                                    activity,
                                    note.as_ref().map(|note| note.path.as_str()),
                                );
                            }
                            self.page
                                .push(&format!("{time} · Confirmed local result · {id}"));
                        } else if let Some(op) = op {
                            self.page.push(&format!(
                                "{time} · Recorded result · {op} · {id} · execution unverified"
                            ));
                        } else {
                            return;
                        }
                        if !context {
                            self.page.push(&output.body.to_text().unwrap_or_default());
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn note(&mut self, time: &str, activity: MemoActivity, path: Option<&str>) {
        let Some(path) = path else {
            self.page
                .push(&format!("{time} · {activity:?} · path unavailable"));
            return;
        };
        let pending = self.unread.remove(path);
        let label = match activity {
            MemoActivity::NoteRead if pending => "Read after reset",
            MemoActivity::NoteRead => "Note read",
            MemoActivity::Requested => return,
            MemoActivity::NoteUpdated => {
                if pending {
                    self.page
                        .push(&format!("Updated before a matching read · {path}"));
                }
                self.saved.insert(path.to_owned());
                "✓ Notes updated"
            }
        };
        self.page.push(&format!("{time} · {label} · {path}"));
    }
}
