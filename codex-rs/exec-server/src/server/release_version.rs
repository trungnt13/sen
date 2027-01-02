//! Include the startup-cached package release version in executor metadata.

use codex_build_info::BuildInfo;

use crate::protocol::EnvironmentInfo;

pub(super) fn local_environment_info() -> EnvironmentInfo {
    let mut info = EnvironmentInfo::local();
    info.executor_version = BuildInfo::get().version().to_string();
    info
}
