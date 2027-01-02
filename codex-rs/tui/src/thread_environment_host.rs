#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ThreadEnvironmentHost {
    Local,
    Mixed,
    Remote,
    Unknown,
}

pub(crate) fn host_from_environments(
    environments: Option<&[codex_app_server_protocol::ThreadEnvironment]>,
) -> ThreadEnvironmentHost {
    let Some(environments) = environments.filter(|environments| !environments.is_empty()) else {
        return ThreadEnvironmentHost::Unknown;
    };
    let local = environments
        .iter()
        .any(|environment| environment.environment_id == codex_exec_server::LOCAL_ENVIRONMENT_ID);
    let remote = environments
        .iter()
        .any(|environment| environment.environment_id != codex_exec_server::LOCAL_ENVIRONMENT_ID);
    match (local, remote) {
        (true, false) => ThreadEnvironmentHost::Local,
        (true, true) => ThreadEnvironmentHost::Mixed,
        (false, true) => ThreadEnvironmentHost::Remote,
        (false, false) => ThreadEnvironmentHost::Unknown,
    }
}
