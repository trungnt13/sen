use super::PreviousSectionState;
use super::SectionTransition;
use super::WorldStateSection;
use super::WorldStateUpdate;
use crate::context::ContextualUserFragment;
use crate::context::environment_context::push_xml_escaped_text;
use codex_protocol::ThreadId;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemKind;
use codex_protocol::models::input_text;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use serde::Deserialize;
use serde::Serialize;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct CurrentAgentState {
    // A fork must assert its identity after the inherited context, even for the same model.
    thread_id: ThreadId,
    role: CurrentAgentRole,
    model: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum CurrentAgentRole {
    Root,
    Subagent,
}

impl CurrentAgentState {
    pub(crate) fn for_session(
        thread_id: ThreadId,
        source: &SessionSource,
        model: &str,
    ) -> Option<Self> {
        let role = match source {
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. }) => {
                CurrentAgentRole::Subagent
            }
            SessionSource::Internal(_) | SessionSource::SubAgent(_) => return None,
            SessionSource::Cli
            | SessionSource::VSCode
            | SessionSource::Exec
            | SessionSource::Mcp
            | SessionSource::Custom(_)
            | SessionSource::Unknown => CurrentAgentRole::Root,
        };
        Some(Self {
            thread_id,
            role,
            model: model.to_owned(),
        })
    }
}

impl WorldStateSection for CurrentAgentState {
    const ID: &'static str = "current_agent";
    type Snapshot = Self;

    fn render_diff(
        &self,
        previous: PreviousSectionState<'_, Self::Snapshot>,
    ) -> SectionTransition<Self::Snapshot> {
        if matches!(previous, PreviousSectionState::Known(previous) if previous == self) {
            return (None, Vec::new());
        }
        (
            Some(self.clone()),
            vec![WorldStateUpdate::fragment(self.clone()).standalone()],
        )
    }
}

impl ContextualUserFragment for CurrentAgentState {
    fn content_kind(&self) -> ContentItemKind {
        ContentItemKind("current_agent.identity".to_owned())
    }

    fn role(&self) -> &'static str {
        "developer"
    }

    fn markers(&self) -> (&'static str, &'static str) {
        Self::type_markers()
    }

    fn type_markers() -> (&'static str, &'static str) {
        ("", "")
    }

    fn body(&self) -> ContentItem {
        let role = match self.role {
            CurrentAgentRole::Root => "root",
            CurrentAgentRole::Subagent => "subagent",
        };
        let mut text = format!("<current_agent role=\"{role}\" model=\"");
        push_xml_escaped_text(&mut text, &self.model);
        text.push_str("\"/>");
        input_text(text)
    }
}
