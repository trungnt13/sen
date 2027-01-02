//! Covers bundled and catalog instructions for Full Access.

use super::ResolvedModelMessages;
use crate::PermissionsInstructions;
use codex_context_fragments::ContextualUserFragment;
use codex_protocol::openai_models::ApprovalMessages;
use codex_protocol::openai_models::ModelMessages;
use codex_protocol::openai_models::PermissionMessages;
use codex_protocol_test_support::ContentItemTestExt;
use pretty_assertions::assert_eq;

#[test]
fn renders_sandbox_mode_text() {
    let rendered = PermissionsInstructions::full_access(ResolvedModelMessages::bundled());
    let text = rendered.body().expect_text();
    assert!(text.starts_with(
        "Filesystem sandboxing defines which files can be read or written. `sandbox_mode` is `danger-full-access`: No filesystem sandboxing - all commands are permitted. Network access is enabled.\n"
    ));
}

#[test]
fn catalog_permission_messages_select_sandbox_mode_and_render_network_access() {
    let catalog = ModelMessages {
        permissions: Some(PermissionMessages {
            danger_full_access: Some("catalog danger {{ network_access }}".into()),
            ..Default::default()
        }),
        approvals: Some(ApprovalMessages {
            never: Some("catalog never".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let rendered = PermissionsInstructions::full_access(ResolvedModelMessages {
        catalog_messages: Some(&catalog),
    });
    assert_eq!(
        rendered.body().expect_text(),
        "catalog danger enabled\ncatalog never\n"
    );
}
