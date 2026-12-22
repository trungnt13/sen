use std::collections::BTreeMap;
use std::collections::HashSet;
use std::fmt::Display;
use std::str::FromStr;
use strum::IntoEnumIterator;

use crate::status_line_labels::compact_model_name;
use crate::status_line_labels::compact_reasoning_label;
use crate::terminal_hyperlinks::HyperlinkLine;
use codex_protocol::ThreadId;

use super::multi_select_picker::MultiSelectItem;
use super::status_line_from_segments;
use super::status_line_setup::StatusLineItem;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum StatusSurfacePreviewItem {
    AppName,
    ProjectName,
    ProjectRoot,
    CurrentDir,
    Hostname,
    Status,
    ActiveAgents,
    ThreadName,
    ThreadTitle,
    GitBranch,
    PullRequestNumber,
    BranchChanges,
    Permissions,
    ApprovalMode,
    ContextRemaining,
    ContextUsed,
    FiveHourLimit,
    WeeklyLimit,
    CodexVersion,
    ContextWindowSize,
    UsedTokens,
    TotalInputTokens,
    CacheHitRate,
    TotalOutputTokens,
    OutputTps,
    ThreadCredits,
    EstimatedThreadCost,
    SessionId,
    FastMode,
    Daybreak,
    RawOutput,
    WorkspaceHeadline,
    Model,
    ModelWithReasoning,
    Reasoning,
    Profile,
    Provider,
    TaskProgress,
    Memento,
}

impl StatusSurfacePreviewItem {
    fn placeholder(self) -> &'static str {
        match self {
            StatusSurfacePreviewItem::AppName => "SEN",
            StatusSurfacePreviewItem::ProjectName => "my-project",
            StatusSurfacePreviewItem::ProjectRoot => "my-project",
            StatusSurfacePreviewItem::CurrentDir => "~/my-project/subdir",
            StatusSurfacePreviewItem::Hostname => "my-host",
            StatusSurfacePreviewItem::Status => "Working",
            StatusSurfacePreviewItem::ActiveAgents => "↳2:5·◫1",
            StatusSurfacePreviewItem::ThreadName => "thread name",
            StatusSurfacePreviewItem::ThreadTitle => "thread title",
            StatusSurfacePreviewItem::GitBranch => "feat/awesome-feature",
            StatusSurfacePreviewItem::PullRequestNumber => "PR #123",
            StatusSurfacePreviewItem::BranchChanges => "+12 -3",
            StatusSurfacePreviewItem::Permissions => "Workspace",
            StatusSurfacePreviewItem::ApprovalMode => "on-request",
            StatusSurfacePreviewItem::ContextRemaining => "Ctx0%left",
            StatusSurfacePreviewItem::ContextUsed => "Ctx0%",
            StatusSurfacePreviewItem::FiveHourLimit => "primary 0%",
            StatusSurfacePreviewItem::WeeklyLimit => "secondary 0%",
            StatusSurfacePreviewItem::CodexVersion => "0.0.0",
            StatusSurfacePreviewItem::ContextWindowSize => "0",
            StatusSurfacePreviewItem::UsedTokens => "0 used",
            StatusSurfacePreviewItem::TotalInputTokens => "0 in",
            StatusSurfacePreviewItem::CacheHitRate => "Cch89.6%",
            StatusSurfacePreviewItem::TotalOutputTokens => "0 out",
            StatusSurfacePreviewItem::OutputTps => "50tps",
            StatusSurfacePreviewItem::ThreadCredits => "5.2 credits",
            StatusSurfacePreviewItem::EstimatedThreadCost => "~$1.82",
            StatusSurfacePreviewItem::SessionId => "550e8400-e29b-41d4",
            StatusSurfacePreviewItem::FastMode => "⚡F",
            StatusSurfacePreviewItem::Daybreak => "Daybreak off",
            StatusSurfacePreviewItem::RawOutput => "raw output",
            StatusSurfacePreviewItem::WorkspaceHeadline => "Workspace headline",
            StatusSurfacePreviewItem::Model => "gpt-5.2-codex",
            StatusSurfacePreviewItem::ModelWithReasoning => "gpt-5.2-codex medium",
            StatusSurfacePreviewItem::Reasoning => "medium",
            StatusSurfacePreviewItem::Profile => "profile: <name>",
            StatusSurfacePreviewItem::Provider => "provider: <id>",
            StatusSurfacePreviewItem::TaskProgress => "Tasks 0/0",
            StatusSurfacePreviewItem::Memento => "C4·R2·S0",
        }
    }

    pub(crate) fn iter() -> impl Iterator<Item = Self> {
        [
            Self::AppName,
            Self::ProjectName,
            Self::ProjectRoot,
            Self::CurrentDir,
            Self::Hostname,
            Self::Status,
            Self::ActiveAgents,
            Self::ThreadName,
            Self::ThreadTitle,
            Self::GitBranch,
            Self::PullRequestNumber,
            Self::BranchChanges,
            Self::Permissions,
            Self::ApprovalMode,
            Self::ContextRemaining,
            Self::ContextUsed,
            Self::FiveHourLimit,
            Self::WeeklyLimit,
            Self::CodexVersion,
            Self::ContextWindowSize,
            Self::UsedTokens,
            Self::TotalInputTokens,
            Self::CacheHitRate,
            Self::TotalOutputTokens,
            Self::OutputTps,
            Self::ThreadCredits,
            Self::EstimatedThreadCost,
            Self::SessionId,
            Self::FastMode,
            Self::Daybreak,
            Self::RawOutput,
            Self::WorkspaceHeadline,
            Self::Model,
            Self::ModelWithReasoning,
            Self::Reasoning,
            Self::Profile,
            Self::Provider,
            Self::TaskProgress,
            Self::Memento,
        ]
        .into_iter()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PreviewValue {
    text: String,
    is_placeholder: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StatusSurfacePreviewData {
    pub(crate) thread_id: Option<ThreadId>,
    pub(crate) pull_request_url: Option<String>,
    values: BTreeMap<StatusSurfacePreviewItem, PreviewValue>,
}

impl Default for StatusSurfacePreviewData {
    fn default() -> Self {
        let mut data = Self {
            thread_id: None,
            pull_request_url: None,
            values: BTreeMap::new(),
        };
        for item in StatusSurfacePreviewItem::iter() {
            data.set_placeholder(item, item.placeholder());
        }
        data
    }
}

impl StatusSurfacePreviewData {
    pub(crate) fn from_iter<I, V>(values: I) -> Self
    where
        I: IntoIterator<Item = (StatusSurfacePreviewItem, V)>,
        V: Into<String>,
    {
        let mut data = Self::default();
        for (item, value) in values {
            data.set_live(item, value);
        }
        data
    }

    pub(crate) fn set_live<V>(&mut self, item: StatusSurfacePreviewItem, value: V)
    where
        V: Into<String>,
    {
        self.values.insert(
            item,
            PreviewValue {
                text: value.into(),
                is_placeholder: false,
            },
        );
    }

    pub(crate) fn set_placeholder<V>(&mut self, item: StatusSurfacePreviewItem, value: V)
    where
        V: Into<String>,
    {
        if self
            .values
            .get(&item)
            .is_some_and(|value| !value.is_placeholder)
        {
            return;
        }
        self.values.insert(
            item,
            PreviewValue {
                text: value.into(),
                is_placeholder: true,
            },
        );
    }

    pub(crate) fn suppress_placeholder(&mut self, item: StatusSurfacePreviewItem) {
        if self
            .values
            .get(&item)
            .is_some_and(|value| value.is_placeholder)
        {
            self.values.remove(&item);
        }
    }

    pub(crate) fn rate_limit_item_name(
        &self,
        item: StatusSurfacePreviewItem,
        fallback: &str,
    ) -> String {
        self.live_value_for(item)
            .and_then(rate_limit_preview_copy)
            .map(|copy| copy.name.to_string())
            .unwrap_or_else(|| fallback.to_string())
    }

    /// Builds canonical, configured-first rows for the status and title pickers.
    pub(crate) fn picker_items<T>(
        &self,
        configured: Option<&[String]>,
        description: impl Fn(T) -> &'static str,
        preview_item: impl Fn(T) -> Option<StatusSurfacePreviewItem>,
    ) -> Vec<MultiSelectItem>
    where
        T: Copy + Display + FromStr + IntoEnumIterator,
    {
        let selected = configured
            .into_iter()
            .flatten()
            .filter_map(|id| id.parse::<T>().ok());
        let mut seen = HashSet::new();
        selected
            .map(|item| (item, true))
            .chain(T::iter().map(|item| (item, false)))
            .filter_map(|(item, enabled)| {
                let id = item.to_string();
                if !seen.insert(id.clone()) {
                    return None;
                }
                let copy = preview_item(item)
                    .filter(|item| {
                        matches!(
                            item,
                            StatusSurfacePreviewItem::FiveHourLimit
                                | StatusSurfacePreviewItem::WeeklyLimit
                        )
                    })
                    .and_then(|item| self.live_value_for(item))
                    .and_then(rate_limit_preview_copy);
                let (name, description) = copy.map_or_else(
                    || (id.clone(), description(item).to_string()),
                    |copy| (copy.name.to_string(), copy.description.to_string()),
                );
                Some(MultiSelectItem {
                    id,
                    name,
                    description: Some(description),
                    enabled,
                    ..Default::default()
                })
            })
            .collect()
    }

    pub(crate) fn value_for(&self, item: StatusSurfacePreviewItem) -> Option<&str> {
        self.values.get(&item).map(|value| value.text.as_str())
    }

    fn live_value_for(&self, item: StatusSurfacePreviewItem) -> Option<&str> {
        self.values
            .get(&item)
            .filter(|value| !value.is_placeholder)
            .map(|value| value.text.as_str())
    }

    pub(crate) fn status_line_for_items<I>(
        &self,
        items: I,
        use_theme_colors: bool,
    ) -> Option<HyperlinkLine>
    where
        I: IntoIterator<Item = StatusLineItem>,
    {
        let segments = items.into_iter().filter_map(|item| {
            let value = self.values.get(&item.preview_item())?;
            let text = match item {
                StatusLineItem::ModelName if value.is_placeholder => {
                    compact_model_name(&value.text)
                }
                StatusLineItem::ModelWithReasoning if value.is_placeholder => format!(
                    "{} {}",
                    compact_model_name(StatusSurfacePreviewItem::Model.placeholder()),
                    compact_reasoning_label(StatusSurfacePreviewItem::Reasoning.placeholder()),
                ),
                StatusLineItem::Reasoning if value.is_placeholder => {
                    compact_reasoning_label(&value.text)
                }
                _ => value.text.clone(),
            };
            Some((item, text))
        });
        status_line_from_segments(
            segments,
            use_theme_colors,
            self.thread_id,
            self.live_value_for(StatusSurfacePreviewItem::PullRequestNumber)
                .and(self.pull_request_url.as_deref()),
        )
    }
}

struct RateLimitPreviewCopy {
    name: &'static str,
    description: &'static str,
}

fn rate_limit_preview_copy(value: &str) -> Option<RateLimitPreviewCopy> {
    let value = value.trim_start();
    if value.starts_with("secondary usage ") {
        Some(RateLimitPreviewCopy {
            name: "secondary-usage-limit",
            description: "Remaining usage on the secondary usage limit (omitted when unavailable)",
        })
    } else if value.starts_with("usage ") {
        Some(RateLimitPreviewCopy {
            name: "usage-limit",
            description: "Remaining usage on the primary usage limit (omitted when unavailable)",
        })
    } else if value.starts_with("5h ") {
        Some(RateLimitPreviewCopy {
            name: "five-hour-limit",
            description: "Remaining usage on the 5-hour usage limit (omitted when unavailable)",
        })
    } else if value.starts_with("daily ") {
        Some(RateLimitPreviewCopy {
            name: "daily-limit",
            description: "Remaining usage on the daily usage limit (omitted when unavailable)",
        })
    } else if value.starts_with("weekly ") {
        Some(RateLimitPreviewCopy {
            name: "weekly-limit",
            description: "Remaining usage on the weekly usage limit (omitted when unavailable)",
        })
    } else if value.starts_with("monthly ") {
        Some(RateLimitPreviewCopy {
            name: "monthly-limit",
            description: "Remaining usage on the monthly usage limit (omitted when unavailable)",
        })
    } else if value.starts_with("annual ") {
        Some(RateLimitPreviewCopy {
            name: "annual-limit",
            description: "Remaining usage on the annual usage limit (omitted when unavailable)",
        })
    } else {
        None
    }
}
