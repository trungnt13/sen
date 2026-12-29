//! Model-facing result budgeting is shared with the app-server thread tools.

#[cfg(test)]
pub(super) use codex_app_server_client::thread_tool_output::MAX_RESPONSE_BYTES;
pub(super) use codex_app_server_client::thread_tool_output::serialize;

#[cfg(test)]
#[path = "dynamic_tools_response_tests.rs"]
mod tests;
