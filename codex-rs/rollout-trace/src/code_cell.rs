use codex_code_mode::RuntimeResponse;

use crate::ModelVisibleCallId;
use crate::ToolCallId;

/// Code Mode cell trace handle that records nothing in SEN.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CodeCellTraceContext;

impl CodeCellTraceContext {
    pub fn record_started(
        &self,
        _model_visible_call_id: impl Into<ModelVisibleCallId>,
        _source_js: impl Into<String>,
    ) {
    }

    pub fn record_initial_response(&self, _response: &RuntimeResponse) {}

    pub fn record_wait_target(&self, _tool_call_id: &ToolCallId) {}

    pub fn record_ended(&self, _response: &RuntimeResponse) {}
}
