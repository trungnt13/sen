//! Local project discovery must not infer ownership of a remote workspace.

use codex_exec_server::EnvironmentManager;

/// Local filesystem discovery is authoritative only for positively local execution.
pub(crate) fn has_only_local_environments(environments: &EnvironmentManager) -> bool {
    let ids = environments.default_environment_ids();
    !ids.is_empty()
        && ids.iter().all(|id| {
            environments
                .get_environment(id)
                .is_some_and(|environment| !environment.is_remote())
        })
}
