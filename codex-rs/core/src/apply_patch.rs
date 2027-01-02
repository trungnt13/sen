use crate::function_tool::FunctionCallError;
use codex_apply_patch::ApplyPatchAction;
use codex_apply_patch::ApplyPatchFileChange;
use codex_protocol::protocol::FileChange;
use codex_utils_path_uri::LegacyAppPathString;
use codex_utils_path_uri::PathUri;
use std::collections::HashMap;
use std::path::PathBuf;

fn approval_path(path: &PathUri, cwd: &PathUri) -> Result<String, FunctionCallError> {
    // An opaque URI can still have an exact native spelling, such as a
    // POSIX directory called C:. Never approve a lossy replacement.
    LegacyAppPathString::from_inferred_path_uri_exact(path)
        .map(LegacyAppPathString::into_string)
        .or_else(|| cwd.relative_path_to(path))
        .ok_or_else(ambiguous_patch_path)
}

fn ambiguous_patch_path() -> FunctionCallError {
    FunctionCallError::RespondToModel(
        "Patch rejected because the approval cannot represent the file paths unambiguously".into(),
    )
}

pub(crate) fn convert_apply_patch_to_protocol(
    action: &ApplyPatchAction,
) -> Result<HashMap<String, FileChange>, FunctionCallError> {
    let mut result = HashMap::with_capacity(action.changes().len());
    for (path, change) in action.changes() {
        let path = approval_path(path, &action.cwd)?;
        let protocol_change = match change {
            ApplyPatchFileChange::Add { content, .. } => FileChange::Add {
                content: content.clone(),
            },
            ApplyPatchFileChange::Delete { content } => FileChange::Delete {
                content: content.clone(),
            },
            ApplyPatchFileChange::Update {
                unified_diff,
                move_path,
                new_content: _new_content,
            } => FileChange::Update {
                unified_diff: unified_diff.clone(),
                move_path: move_path
                    .as_ref()
                    .map(|path| approval_path(path, &action.cwd).map(PathBuf::from))
                    .transpose()?,
            },
        };
        // Keep the raw spelling. Windows PathBuf treats the two POSIX files
        // named `a/b` and `a\b` as the same key.
        if result.insert(path, protocol_change).is_some() {
            return Err(ambiguous_patch_path());
        }
    }
    Ok(result)
}

#[cfg(test)]
#[path = "apply_patch_tests.rs"]
mod tests;
