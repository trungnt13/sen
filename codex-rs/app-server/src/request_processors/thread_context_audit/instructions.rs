use super::Page;
use codex_core::CodexThread;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemProvenance;
use codex_protocol::models::ResponseItem;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutLine;
use serde_json::Value;

#[tracing::instrument(skip_all)]
pub(super) async fn read_current(thread: &CodexThread, page: &mut Page) {
    let (base, loaded) = thread.applied_instructions().await;
    page.push("Current thread instructions · not a record of what was sent");
    page.push("\nLoaded user, thread and project instructions");
    page.push(loaded.as_deref().unwrap_or("None loaded"));
    let sources = thread.instruction_sources().await;
    if !sources.is_empty() {
        page.push("\nCurrent source paths · read separately from the loaded text");
        for path in sources {
            page.push(&path.to_string());
        }
    }
    page.push("\nConfigured developer instructions");
    page.push(
        thread
            .config()
            .await
            .developer_instructions
            .as_deref()
            .unwrap_or("None configured"),
    );
    page.push("\nCurrent base instruction text");
    page.push(&base);
    page.push("\nHistorical instructions · saved SEN records, not provider receipt");
    page.push("Missing records and provider-internal instructions are unavailable.");
}

pub(super) fn observe(page: &mut Page, line: &RolloutLine) {
    let time = &line.timestamp;
    match &line.item {
        RolloutItem::WorldState(record) => {
            let Some(agents_md) = record.state.get("agents_md") else {
                return;
            };
            let kind = if record.full { "snapshot" } else { "change" };
            page.push(&format!("\n{time} · AGENTS.md {kind}"));
            match agents_md {
                Value::Null => page.push("AGENTS.md state removed."),
                Value::Object(fields) => {
                    if let Some(directory) = fields.get("directory") {
                        if let Some(directory) = directory.as_str() {
                            page.push(&format!("Directory · {directory}"));
                        } else if directory.is_null() && !record.full {
                            page.push("Directory cleared.");
                        }
                    }
                    match fields.get("text") {
                        Some(Value::String(text)) => page.push(text),
                        Some(Value::Null) if !record.full => page.push("Instruction text removed."),
                        Some(Value::Null) | None if record.full => {
                            page.push("No instruction text in this snapshot.");
                        }
                        _ => {}
                    }
                }
                _ => page.push("Recorded AGENTS.md state unavailable in this format."),
            }
        }
        RolloutItem::ResponseItem(record) => {
            let ResponseItem::Message {
                role,
                content,
                internal_chat_message_metadata_passthrough: metadata,
                ..
            } = record.item.as_ref()
            else {
                return;
            };
            if !matches!(role.as_str(), "developer" | "system") {
                return;
            }
            let sources = metadata
                .as_ref()
                .and_then(|m| m.content_item_metadata.as_deref());
            for (index, part) in content.iter().enumerate() {
                let source = match sources
                    .and_then(|parts| parts.get(index))
                    .map(|m| &m.provenance)
                {
                    None | Some(ContentItemProvenance::Unknown) => "Source unknown",
                    Some(ContentItemProvenance::DeveloperInstructions {
                        from_additional_requirements: false,
                    }) => "Configured developer instructions",
                    Some(ContentItemProvenance::DeveloperInstructions {
                        from_additional_requirements: true,
                    }) => "Additional requirements",
                    Some(ContentItemProvenance::Skills) => "Skills",
                    Some(ContentItemProvenance::AgentsMd) => "AGENTS.md",
                    Some(ContentItemProvenance::Harness { hook: false }) => "SEN harness",
                    Some(ContentItemProvenance::Harness { hook: true }) => "Command hook",
                    Some(ContentItemProvenance::Tool { .. }) => "Tool context",
                    Some(ContentItemProvenance::User) => "User input",
                };
                page.push(&format!(
                    "\n{time} · {role} · Recorded attribution (unverified): {source}"
                ));
                match part {
                    ContentItem::InputText { text } | ContentItem::OutputText { text, .. } => {
                        page.push(text);
                    }
                    _ => page.push("Non-text part not displayed."),
                }
            }
            if content.is_empty() {
                page.push(&format!("\n{time} · {role} · No readable text recorded"));
            }
        }
        _ => {}
    }
}
