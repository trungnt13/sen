use codex_app_server_protocol::ThreadSourceKind;
use codex_protocol::protocol::SessionSource as CoreSessionSource;
use codex_thread_store::ThreadSearchSourceKind;

/// Use the same role check for list, final search results and streaming matches.
/// Only explicit client filters may narrow the storage query by origin.
pub(crate) fn compute_source_filters(
    source_kinds: Option<Vec<ThreadSourceKind>>,
) -> (Vec<CoreSessionSource>, Option<Vec<ThreadSearchSourceKind>>) {
    let Some(kinds) = source_kinds.filter(|kinds| !kinds.is_empty()) else {
        return (
            Vec::new(),
            Some(vec![ThreadSearchSourceKind::ListedByDefault]),
        );
    };
    let allowed_sources = kinds
        .iter()
        .map(|kind| match kind {
            ThreadSourceKind::Cli => Some(CoreSessionSource::Cli),
            ThreadSourceKind::VsCode => Some(CoreSessionSource::VSCode),
            ThreadSourceKind::UserSession
            | ThreadSourceKind::Exec
            | ThreadSourceKind::AppServer
            | ThreadSourceKind::Unknown
            | ThreadSourceKind::SubAgent
            | ThreadSourceKind::SubAgentReview
            | ThreadSourceKind::SubAgentCompact
            | ThreadSourceKind::SubAgentThreadSpawn
            | ThreadSourceKind::SubAgentOther => None,
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default();
    let filter = kinds
        .into_iter()
        .map(|kind| match kind {
            ThreadSourceKind::Cli => ThreadSearchSourceKind::Cli,
            ThreadSourceKind::VsCode => ThreadSearchSourceKind::VsCode,
            ThreadSourceKind::UserSession => ThreadSearchSourceKind::UserSession,
            ThreadSourceKind::Exec => ThreadSearchSourceKind::Exec,
            ThreadSourceKind::AppServer => ThreadSearchSourceKind::AppServer,
            ThreadSourceKind::SubAgent => ThreadSearchSourceKind::SubAgent,
            ThreadSourceKind::SubAgentReview => ThreadSearchSourceKind::SubAgentReview,
            ThreadSourceKind::SubAgentCompact => ThreadSearchSourceKind::SubAgentCompact,
            ThreadSourceKind::SubAgentThreadSpawn => ThreadSearchSourceKind::SubAgentThreadSpawn,
            ThreadSourceKind::SubAgentOther => ThreadSearchSourceKind::SubAgentOther,
            ThreadSourceKind::Unknown => ThreadSearchSourceKind::Unknown,
        })
        .collect();
    (allowed_sources, Some(filter))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_protocol::ThreadId;
    use codex_protocol::protocol::SubAgentSource as CoreSubAgentSource;
    use pretty_assertions::assert_eq;
    use std::path::Path;
    use uuid::Uuid;

    #[test]
    fn compute_source_filters_defaults_to_user_sessions() {
        let (allowed_sources, filter) = compute_source_filters(/*source_kinds*/ None);

        assert_eq!(allowed_sources, Vec::new());
        assert_eq!(filter, Some(vec![ThreadSearchSourceKind::ListedByDefault]));
    }

    #[test]
    fn compute_source_filters_empty_means_user_sessions() {
        let (allowed_sources, filter) = compute_source_filters(Some(Vec::new()));

        assert_eq!(allowed_sources, Vec::new());
        assert_eq!(filter, Some(vec![ThreadSearchSourceKind::ListedByDefault]));
    }

    #[test]
    fn compute_source_filters_pushes_exact_origins_to_storage() {
        let source_kinds = vec![ThreadSourceKind::Cli, ThreadSourceKind::VsCode];
        let (allowed_sources, filter) = compute_source_filters(Some(source_kinds));

        assert_eq!(
            allowed_sources,
            vec![CoreSessionSource::Cli, CoreSessionSource::VSCode]
        );
        assert_eq!(
            filter,
            Some(vec![
                ThreadSearchSourceKind::Cli,
                ThreadSearchSourceKind::VsCode
            ])
        );
    }

    #[test]
    fn compute_source_filters_subagent_variant_requires_post_filtering() {
        let source_kinds = vec![ThreadSourceKind::SubAgentReview];
        let (allowed_sources, filter) = compute_source_filters(Some(source_kinds));

        assert_eq!(allowed_sources, Vec::new());
        assert_eq!(filter, Some(vec![ThreadSearchSourceKind::SubAgentReview]));
    }

    #[test]
    fn source_kind_matches_distinguishes_subagent_variants() {
        let parent_thread_id =
            ThreadId::from_string(&Uuid::new_v4().to_string()).expect("valid thread id");
        let review = CoreSessionSource::SubAgent(CoreSubAgentSource::Review);
        let spawn = CoreSessionSource::SubAgent(CoreSubAgentSource::ThreadSpawn {
            parent_thread_id,
            depth: 1,
            agent_path: None,
            agent_nickname: None,
            agent_role: None,
        });

        assert!(ThreadSearchSourceKind::SubAgentReview.matches(
            &review,
            /*thread_source*/ None,
            Path::new("")
        ));
        assert!(!ThreadSearchSourceKind::SubAgentThreadSpawn.matches(
            &review,
            /*thread_source*/ None,
            Path::new("")
        ));
        assert!(ThreadSearchSourceKind::SubAgentThreadSpawn.matches(
            &spawn,
            /*thread_source*/ None,
            Path::new("")
        ));
        assert!(!ThreadSearchSourceKind::SubAgentReview.matches(
            &spawn,
            /*thread_source*/ None,
            Path::new("")
        ));
    }
}
