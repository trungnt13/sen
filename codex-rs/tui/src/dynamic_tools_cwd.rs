//! Directory selection for the local TUI's approval-gated create_thread tool.

use crate::app_server_session::is_method_not_found;
use crate::config_update::EffectiveConfig;
use crate::dynamic_tools_mcp::ThreadToolTransport;
use codex_app_server_client::AppServerRequestHandle;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ProjectListParams;
use codex_app_server_protocol::ProjectListResponse;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::SandboxMode;
use codex_app_server_protocol::SandboxPolicy;
use codex_config::config_toml::ConfigToml;
use codex_config::loader::discover_project_root;
use codex_exec_server::LOCAL_FS;
use codex_git_utils::resolve_root_git_project_for_trust;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_absolute_path::canonicalize_existing_preserving_symlinks;
use std::path::Path;
use uuid::Uuid;

pub(super) async fn resolve(
    handle: &AppServerRequestHandle,
    source: &Path,
    requested: Option<String>,
) -> Result<Option<(AbsolutePathBuf, EffectiveConfig)>, String> {
    let Some(requested) = requested else {
        return Ok(None);
    };
    if requested.trim().is_empty() {
        return Err("cwd must not be empty".to_owned());
    }
    // Preserve logical path spellings for project trust, just like TUI --cd.
    let path = canonicalize_existing_preserving_symlinks(&source.join(requested))
        .and_then(AbsolutePathBuf::from_absolute_path_checked)
        .map_err(|error| format!("Cannot resolve cwd: {error}"))?;
    if !path.is_dir() {
        return Err("cwd must be a directory".to_owned());
    }
    if path.as_path() == source {
        return Ok(None);
    }
    let cwd = path.to_str().ok_or("cwd must be valid UTF-8")?.to_owned();
    let config = crate::config_update::read_effective_config_with_layers(handle, cwd)
        .await
        .map_err(|error| error.to_string())?;
    ThreadToolTransport::check_mcp_namespace(&config.config).map_err(|error| error.to_string())?;
    Ok(Some((path, config)))
}

pub(super) async fn sandbox(
    cwd: &AbsolutePathBuf,
    defaults: EffectiveConfig,
    source: &SandboxPolicy,
) -> Result<Option<SandboxMode>, String> {
    if matches!(source, SandboxPolicy::ExternalSandbox { .. }) {
        return Err("Cannot change cwd under an external sandbox".to_owned());
    }
    // Match thread/start's exact cwd and main-checkout lookup. A writable start
    // can persist trust for an undecided repository, even from a linked worktree.
    let mut config = defaults.config;
    let projects = config
        .additional
        .remove("projects")
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| error.to_string())?
        .flatten();
    let settings = ConfigToml {
        projects,
        ..ConfigToml::default()
    };
    let root = resolve_root_git_project_for_trust(LOCAL_FS.as_ref(), cwd).await;
    let project = settings.get_active_project(cwd.as_path(), root.as_deref());
    if !matches!(source, SandboxPolicy::ReadOnly { .. }) {
        if project.is_some_and(|project| project.trust_level.is_some()) {
            return Ok(None);
        }
        // Unmarked directories without a project layer never persist trust.
        if root.is_none()
            && defaults.layers.is_some_and(|layers| {
                !layers
                    .iter()
                    .any(|layer| layer["name"]["type"] == "project")
            })
        {
            let mut markers = serde_json::from_value::<Option<Vec<String>>>(
                config
                    .additional
                    .remove("project_root_markers")
                    .unwrap_or_default(),
            )
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
            markers.extend(codex_config::default_project_root_markers());
            if discover_project_root(LOCAL_FS.as_ref(), cwd, &markers)
                .await
                .map_err(|error| error.to_string())?
                .is_none()
            {
                return Ok(None);
            }
        }
    }
    // Selecting a legacy sandbox would discard a named profile's read denials.
    if let Some(id) = config
        .additional
        .get("default_permissions")
        .and_then(serde_json::Value::as_str)
        && !id.starts_with(':')
    {
        return Err("Cannot enforce read-only access without replacing the destination's named permission profile".to_owned());
    }
    Ok(Some(SandboxMode::ReadOnly))
}

pub(super) async fn project_id(
    handle: &AppServerRequestHandle,
    cwd: &AbsolutePathBuf,
) -> Result<Option<String>, String> {
    let cwd = cwd
        .canonicalize()
        .map_err(|error| format!("Cannot resolve cwd: {error}"))?;
    let mut cursor = None;
    let mut best_depth = 0;
    let mut best_id = None;
    loop {
        let page: ProjectListResponse = match handle
            .request_typed(ClientRequest::ProjectList {
                request_id: RequestId::String(format!("tui-dynamic-{}", Uuid::new_v4())),
                params: ProjectListParams {
                    cursor,
                    limit: None,
                    sort_key: None,
                    sort_direction: None,
                },
            })
            .await
        {
            Ok(page) => page,
            Err(error) if is_method_not_found(&error) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        // Prefer the most specific containing root. Ties across projects are ambiguous.
        for project in page.data {
            for root in project.roots {
                let Ok(path) = root.path.canonicalize() else {
                    continue;
                };
                if !cwd.starts_with(path.as_path()) {
                    continue;
                }
                let depth = path.components().count();
                if depth > best_depth {
                    best_depth = depth;
                    best_id = Some(project.id.clone());
                } else if depth == best_depth && best_id.as_ref() != Some(&project.id) {
                    best_id = None;
                }
            }
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(best_id);
        }
    }
}
