use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::Path;
use std::time::SystemTime;

use anyhow::Result;
use codex_protocol::protocol::SessionSource;
use uuid::Uuid;

use crate::FEEDBACK_DIAGNOSTICS_ATTACHMENT_FILENAME;
use crate::FeedbackAttachment;
use crate::FeedbackSnapshot;
use crate::FeedbackUploadOptions;
use crate::MAX_EVENT_BYTES;
use crate::archive;

pub(super) struct FeedbackReport<'a> {
    pub(super) title: String,
    pub(super) reason: Option<&'a str>,
    pub(super) tags: BTreeMap<String, String>,
    pub(super) is_error: bool,
    pub(super) has_custom_title: bool,
}

impl FeedbackSnapshot {
    /// Atomically saves the consent-selected report and attachments without uploading.
    /// Existing paths are rejected and failures never publish a partial archive.
    pub fn save_feedback(&self, options: FeedbackUploadOptions<'_>, path: &Path) -> Result<()> {
        let report = self.feedback_report(
            options.classification,
            options.reason,
            options.tags,
            options.session_source.as_ref(),
        );
        let event_id = Uuid::new_v4();
        let timestamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?;
        let timestamp = if timestamp.subsec_nanos() == 0 {
            serde_json::json!(timestamp.as_secs())
        } else {
            serde_json::json!(timestamp.as_secs_f64())
        };
        // Keep the archive report schema compatible without the upload SDK.
        let mut json = serde_json::json!({
            "event_id": event_id.simple().to_string(),
            "message": report.title,
            "timestamp": timestamp,
            "tags": report.tags,
        });
        if !report.is_error {
            json["level"] = serde_json::json!("info");
        }
        if report.has_custom_title {
            json["fingerprint"] = serde_json::json!([event_id.to_string()]);
        }
        if let Some(reason) = report.reason {
            json["exception"] =
                serde_json::json!({"values": [{"type": report.title, "value": reason}]});
        }
        let report = serde_json::to_vec(&json)?;
        anyhow::ensure!(
            report.len() <= MAX_EVENT_BYTES,
            "feedback event exceeds the size limit"
        );
        let logs = options
            .include_logs
            .then(|| self.log_attachment(options.logs_override));
        let diagnostics = self
            .feedback_diagnostics_attachment_text(options.include_logs)
            .map(|text| FeedbackAttachment {
                buffer: text.into_bytes(),
                filename: FEEDBACK_DIAGNOSTICS_ATTACHMENT_FILENAME.to_string(),
                content_type: Some("text/plain".to_string()),
            });
        archive::save(
            path,
            &report,
            logs.into_iter()
                .chain(options.extra_attachments)
                .chain(diagnostics)
                .map(archive::Input::Owned)
                .chain(
                    options
                        .extra_attachment_paths
                        .iter()
                        .map(archive::Input::Path),
                ),
            options.rollouts,
            archive::Limits::default(),
        )
    }

    pub(super) fn feedback_report<'a>(
        &self,
        classification: &str,
        reason: Option<&'a str>,
        tags: Option<&BTreeMap<String, String>>,
        session_source: Option<&SessionSource>,
    ) -> FeedbackReport<'a> {
        let custom_title = tags
            .and_then(|tags| tags.get("feedback_title"))
            .map(|title| title.trim())
            .filter(|title| !title.is_empty());
        let title = custom_title.map_or_else(
            || {
                format!(
                    "[{}]: Codex session {}",
                    display_classification(classification),
                    self.thread_id
                )
            },
            str::to_owned,
        );
        FeedbackReport {
            title,
            reason,
            tags: self.upload_tags(classification, reason, tags, session_source),
            is_error: matches!(classification, "bug" | "bad_result" | "safety_check"),
            has_custom_title: custom_title.is_some(),
        }
    }

    pub(super) fn upload_tags(
        &self,
        classification: &str,
        reason: Option<&str>,
        client_tags: Option<&BTreeMap<String, String>>,
        session_source: Option<&SessionSource>,
    ) -> BTreeMap<String, String> {
        let cli_version = env!("CARGO_PKG_VERSION");
        let mut tags = BTreeMap::from([
            (String::from("thread_id"), self.thread_id.to_string()),
            (String::from("classification"), classification.to_string()),
            (String::from("cli_version"), cli_version.to_string()),
        ]);
        if let Some(source) = session_source {
            tags.insert(String::from("session_source"), source.to_string());
        }
        if let Some(reason) = reason {
            // Sentry tags cannot contain newlines or exceed 200 characters. Keep the
            // full comment in the exception body and a preview for tag consumers.
            let preview = reason
                .chars()
                .take(200)
                .map(|ch| if matches!(ch, '\r' | '\n') { ' ' } else { ch })
                .collect();
            tags.insert(String::from("reason"), preview);
        }

        let reserved = [
            "thread_id",
            "classification",
            "cli_version",
            "session_source",
            "reason",
        ];
        if let Some(client_tags) = client_tags {
            for (key, value) in client_tags {
                if reserved.contains(&key.as_str()) {
                    continue;
                }
                if let Entry::Vacant(entry) = tags.entry(key.clone()) {
                    entry.insert(value.clone());
                }
            }
        }
        for (key, value) in &self.tags {
            if reserved.contains(&key.as_str()) {
                continue;
            }
            if let Entry::Vacant(entry) = tags.entry(key.clone()) {
                entry.insert(value.clone());
            }
        }

        tags
    }
}

fn display_classification(classification: &str) -> String {
    match classification {
        "bug" => "Bug".to_string(),
        "bad_result" => "Bad result".to_string(),
        "good_result" => "Good result".to_string(),
        "safety_check" => "Safety check".to_string(),
        _ => "Other".to_string(),
    }
}
