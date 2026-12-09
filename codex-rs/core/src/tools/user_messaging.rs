//! Admission tracking for nested User Messaging sends.

use crate::function_tool::FunctionCallError;
use crate::session::session::Session;
use crate::tools::context::ToolCallSource;
use codex_tools::ToolName;
use tokio_util::task::task_tracker::TaskTrackerToken;

pub(super) fn admit_code_mode_send(
    session: &Session,
    source: &ToolCallSource,
    tool_name: &ToolName,
) -> Result<Option<TaskTrackerToken>, FunctionCallError> {
    // All User Messaging aliases end in `send_message`; confirmation checks the exact identity.
    if !matches!(source, ToolCallSource::CodeMode { .. })
        || !tool_name.name.ends_with("send_message")
    {
        return Ok(None);
    }
    session.track_code_mode_message().map(Some).ok_or_else(|| {
        FunctionCallError::RespondToModel("code mode nested tool call cancelled".to_owned())
    })
}
