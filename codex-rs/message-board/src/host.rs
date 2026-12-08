//! Host capabilities needed by a board without depending on codex-core.

use crate::FollowupResult;
use crate::PostPreview;
use chrono::DateTime;
use chrono::Utc;
use codex_protocol::AgentPath;
use codex_protocol::ThreadId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result;
use futures::future::BoxFuture;
use uuid::Uuid;

/// A board-authorized child retained until the post commits or the write is abandoned.
pub struct PreparedFollowup {
    pub child: ThreadId,
    pub dispatch: Box<dyn FnOnce(Uuid) -> BoxFuture<'static, FollowupResult> + Send>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationDelivery {
    Accepted,
    SkippedInactive,
}

/// Board-scoped membership, clock and notification access supplied by the host.
///
/// The host remains authoritative for membership even when runtimes are unloaded.
/// Clock reads use the posting agent's configured source.
/// Notifications follow the host's ordinary queue-only agent-message scheduling
/// and wake policy, and may be buffered for an idle recipient.
/// Acceptance does not guarantee that the model has consumed the notification.
/// Backends may implement these capabilities with local handles or remote RPCs.
pub trait MessageBoardHost: Send + Sync {
    fn agent_path(&self, caller: ThreadId) -> BoxFuture<'_, Result<AgentPath>>;

    fn resolve_agent(&self, path: AgentPath) -> BoxFuture<'_, Result<ThreadId>>;

    fn current_time(&self, caller: ThreadId) -> BoxFuture<'_, Result<DateTime<Utc>>>;

    /// Push metadata and a bounded preview. Full content is retrieved through bounded reads.
    fn notify(
        &self,
        recipient: ThreadId,
        post: PostPreview,
    ) -> BoxFuture<'_, Result<NotificationDelivery>>;

    /// Advertise follow-up only for a host that can authorize and start a direct child.
    fn supports_followup(&self) -> bool {
        false
    }

    /// Authorize a direct child before writing. Preparation must not start a turn.
    /// Invoke the returned dispatch only on the first successful commit.
    fn prepare_followup(
        &self,
        _caller: ThreadId,
        _path: AgentPath,
        _parent_turn_id: String,
    ) -> BoxFuture<'_, Result<PreparedFollowup>> {
        Box::pin(async {
            Err(CodexErr::UnsupportedOperation(
                "resolving a message-board follow-up target".into(),
            ))
        })
    }
}
