use super::*;
use crate::context::world_state::WorldState;
use pretty_assertions::assert_eq;

#[test]
fn catalog_role_updates_when_the_role_changes() {
    let catalog_role = |base: &str| MultiAgentRoleInstructions::Composed {
        version: codex_protocol::protocol::MultiAgentVersion::V2,
        base: base.to_string(),
        omit_update_plan_instructions: false,
        tools_in_code_mode: true,
        wait_agent_enabled: false,
        expose_model_overrides: false,
    };
    let previous_hint = MultiAgentUsageHintState::new(catalog_role("Previous role."));
    let mut previous = WorldState::default();
    previous.add_section(previous_hint);
    let (previous_snapshot, previous_fragments) = previous.render_full_fragments();
    let history = previous_fragments
        .into_iter()
        .map(ContextualUserFragment::into_boxed_response_item)
        .collect::<Vec<_>>();

    let current_role = catalog_role("Current role.");
    let current_hint = MultiAgentUsageHintState::new(current_role.clone());
    let mut current = WorldState::default();
    current.add_section(current_hint);

    let updates = crate::context_manager::updates::merge_world_state_updates(
        current
            .render_history_diff(Some(&previous_snapshot), &history)
            .1,
    );
    assert_eq!(
        updates,
        vec![ContextualUserFragment::into(current_role.with_metadata(
            codex_protocol::models::ContentItemMetadata::tool(/*namespace*/ None)
        )),],
    );
}
