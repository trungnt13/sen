use std::sync::Arc;

use crate::agent::types::ResolvedMultiAgentV2UsageHints;
use crate::config::Config;
use crate::config::MultiAgentV2Config;
use crate::config::SpawnRestriction;
use crate::context::ContextualUserFragment;
use crate::context::MultiAgentRoleInstructions;
use crate::context::MultiAgentUsageHint;
use crate::context::world_state::ModelCatalogChange;
use crate::context::world_state::ModelCatalogState;
use crate::context::world_state::MultiAgentGuidanceState;
use crate::session::step_context::StepContext;
use codex_context_fragments::set_annotated_content;
use codex_context_fragments::to_annotated_content;
use codex_prompts::ResolvedMessage;
use codex_prompts::ResolvedMultiAgentMessages;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemProvenance;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;

pub(crate) fn remove_unavailable_agent_context(
    input: &mut Vec<Arc<ResponseItem>>,
    restriction: SpawnRestriction,
) {
    input.retain_mut(|item| {
        let ResponseItem::Message {
            role,
            content,
            internal_chat_message_metadata_passthrough,
            ..
        } = item.as_ref()
        else {
            return true;
        };
        if role != "developer" {
            return true;
        }
        let metadata = internal_chat_message_metadata_passthrough.as_ref();
        let kinds = metadata
            .and_then(|metadata| metadata.content_item_kinds.as_deref())
            .unwrap_or_default();
        let sources = metadata
            .and_then(|metadata| metadata.content_item_metadata.as_deref())
            .unwrap_or_default();
        let unavailable = |index: usize, content: &ContentItem| {
            let kind = kinds.get(index).map_or("", |kind| kind.as_str());
            if matches!(kind, MultiAgentGuidanceState::KIND | "multi_agent.model_catalog" | "multi_agent.model_catalog_change")
                || matches!(kind, "" | "unknown") && matches!(content, ContentItem::InputText { text }
                    if ModelCatalogState::matches_text(text) || ModelCatalogChange::matches_text(text)
                        || text.starts_with("<multi_agent_guidance>") && text.ends_with("</multi_agent_guidance>"))
            {
                return true;
            }
            if restriction == SpawnRestriction::DepthLimit {
                return false;
            }
            kind == MultiAgentRoleInstructions::KIND
                // Older rollouts could omit provenance. Preserve their known fork
                // boundary, not the stale role hints that shared its kind.
                || kind == MultiAgentUsageHint::KIND
                    && match sources.get(index).map(|source| &source.provenance) {
                        Some(ContentItemProvenance::Tool { .. }) => true,
                        None | Some(ContentItemProvenance::Unknown) => matches!(
                            content,
                            ContentItem::InputText { text }
                                if !text.starts_with("You are now a newly spawned child agent. ")
                        ),
                        Some(_) => false,
                    }
                || matches!(kind, "" | "unknown")
                    && matches!(content, ContentItem::InputText { text } if MultiAgentRoleInstructions::matches_text(text))
        };
        let removed: Vec<_> = content
            .iter()
            .enumerate()
            .filter_map(|(index, content)| unavailable(index, content).then_some(index))
            .collect();
        if removed.is_empty() {
            return true;
        }
        if removed.len() == content.len() {
            return false;
        }
        let item = Arc::make_mut(item);
        let Some(content) = to_annotated_content(item) else {
            return true;
        };
        let retained = content
            .into_iter()
            .enumerate()
            .filter_map(|(index, part)| (!removed.contains(&index)).then_some(part))
            .collect();
        // A mixed message no longer has the original provider-visible content.
        item.set_id(None);
        set_annotated_content(item, retained).is_some()
    });
}

pub(super) fn usage_hint_text(step_context: &StepContext) -> Option<MultiAgentRoleInstructions> {
    let turn_context = step_context.turn.as_ref();
    if !turn_context.multi_agent_version.uses_v2_runtime() {
        return None;
    }
    if turn_context
        .config
        .subagent_collaboration_disabled(&turn_context.session_source)
    {
        return Some(MultiAgentRoleInstructions::RestrictedChild);
    }

    let multi_agent_messages = ResolvedMultiAgentMessages::for_roles(
        turn_context.multi_agent_version,
        Some(&step_context.settings.model_info),
    );
    // Native parents can only delegate fresh tasks. Don't teach the general
    // history-fork policy or replace explicit role or model guidance.
    let config = &turn_context.config.multi_agent_v2;
    if crate::external_runtime::is_native_model(&step_context.settings.model_info.slug)
        && turn_context.multi_agent_version == MultiAgentVersion::V2
        && !turn_context.session_source.is_non_root_agent()
        && !config.disable_native_tools
        && config.root_agent_usage_hint_text.is_none()
        && multi_agent_messages.root.catalog_override().is_none()
        && config.requires_spawn_agent_model()
    {
        return Some(MultiAgentRoleInstructions::Configured(
            "Agents share your workspace. Check list_agents and reuse workers via followup_task before spawn_agent. Specify model, fork_turns=none and a self-contained assignment. Board posts are passive.".into(),
        ));
    }
    let snapshot = resolve_usage_hints(
        &turn_context.config.multi_agent_v2,
        multi_agent_messages,
        !turn_context.config.update_plan_enabled && turn_context.config.model_catalog.is_none(),
    );
    match &turn_context.session_source {
        SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. }) => snapshot
            .subagent
            .map(|role| child_role(&turn_context.config, &turn_context.session_source, role)),
        SessionSource::Cli
        | SessionSource::VSCode
        | SessionSource::Exec
        | SessionSource::Mcp
        | SessionSource::Custom(_)
        | SessionSource::Unknown => snapshot.root,
        SessionSource::Internal(_) | SessionSource::SubAgent(_) => None,
    }
}

pub(crate) fn child_role(
    config: &Config,
    source: &SessionSource,
    role: MultiAgentRoleInstructions,
) -> MultiAgentRoleInstructions {
    // Select a non-delegating role, without editing user-supplied instructions.
    if let MultiAgentRoleInstructions::Composed {
        version: MultiAgentVersion::V2,
        base,
        ..
    } = &role
        && config.child_spawn_depth(source).is_err()
    {
        let default =
            ResolvedMultiAgentMessages::for_roles(MultiAgentVersion::V2, /*model*/ None);
        let intro = if config.model_catalog.is_some() && base != default.subagent.text() {
            base.as_str()
        } else {
            "You are an agent in a team of agents collaborating to complete a task."
        };
        return MultiAgentRoleInstructions::Configured(format!(
            "{intro}\nYou cannot spawn agents. Agents share the working directory. Your final response goes to your parent."
        ));
    }
    role
}

pub(crate) fn resolve_usage_hints(
    config: &MultiAgentV2Config,
    multi_agent_messages: ResolvedMultiAgentMessages<'_>,
    omit_update_plan_instructions: bool,
) -> ResolvedMultiAgentV2UsageHints {
    let resolve_role = |configured: Option<&str>, message: ResolvedMessage<'_>| {
        // Configured roles take precedence; empty configured or catalog roles suppress fallback.
        if let Some(configured) = configured {
            return (!configured.is_empty())
                .then(|| MultiAgentRoleInstructions::Configured(configured.to_owned()));
        }

        let base = message.text();
        if base.is_empty() || config.disable_native_tools {
            return None;
        }
        Some(MultiAgentRoleInstructions::Composed {
            version: multi_agent_messages.role_version,
            base: base.to_owned(),
            omit_update_plan_instructions,
            tools_in_code_mode: multi_agent_messages
                .tools_in_code_mode
                .unwrap_or(!config.non_code_mode_only),
            wait_agent_enabled: config.wait_agent_enabled,
            expose_model_overrides: config.expose_spawn_agent_model_overrides
                && !config.requires_spawn_agent_model(),
        })
    };

    ResolvedMultiAgentV2UsageHints {
        root: resolve_role(
            config.root_agent_usage_hint_text.as_deref(),
            multi_agent_messages.root,
        ),
        subagent: resolve_role(
            config.subagent_usage_hint_text.as_deref(),
            multi_agent_messages.subagent,
        ),
    }
}
