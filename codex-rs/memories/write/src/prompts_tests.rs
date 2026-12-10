use super::*;
use codex_models_manager::model_info::model_info_from_slug;
use pretty_assertions::assert_eq;
use tempfile::tempdir;

#[test]
fn rollout_token_limit_reserves_space_based_on_model_context_window() {
    let mut model_info = model_info_from_slug("gpt-5.3-codex");
    model_info.context_window = Some(123_000);
    let expected_rollout_token_limit = usize::try_from(
        ((123_000_i64 * model_info.effective_context_window_percent) / 100)
            * crate::stage_one::CONTEXT_WINDOW_PERCENT
            / 100,
    )
    .unwrap();

    assert_eq!(
        rollout_token_limit(&model_info),
        expected_rollout_token_limit
    );
}

#[test]
fn rollout_token_limit_uses_default_when_model_context_window_missing() {
    let mut model_info = model_info_from_slug("gpt-5.3-codex");
    model_info.context_window = None;
    model_info.max_context_window = None;

    assert_eq!(
        rollout_token_limit(&model_info),
        crate::stage_one::DEFAULT_ROLLOUT_TOKEN_LIMIT
    );
}

#[test]
fn build_consolidation_prompt_points_to_workspace_diff_and_extension_tree() {
    let temp = tempdir().unwrap();
    let memory_root = temp.path().join(codex_protocol::MEMORIES_DIRECTORY);
    let memory_extensions_root = memory_root.join("extensions");
    std::fs::create_dir_all(&memory_extensions_root).unwrap();

    let prompt = build_consolidation_prompt(&memory_root);

    assert!(prompt.contains(&format!(
        "Read `phase2_workspace_diff.md` in `{}/` first.",
        memory_root.display()
    )));
    assert!(prompt.contains(&format!(
        "Memory extensions (under {}/):",
        memory_extensions_root.display()
    )));
    assert!(prompt.contains("workspace diff shows deleted extension resource files"));
}
