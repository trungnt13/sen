use codex_protocol::models::ResponseItem;
use std::sync::Arc;

pub(crate) fn input_call_id(item: &ResponseItem) -> Option<&str> {
    match item {
        ResponseItem::FunctionCall { call_id, .. }
        | ResponseItem::CustomToolCall { call_id, .. } => Some(call_id),
        ResponseItem::ToolSearchCall { call_id, .. }
        | ResponseItem::LocalShellCall { call_id, .. } => call_id.as_deref(),
        _ => None,
    }
}

pub(crate) fn output_call_id(item: &ResponseItem) -> Option<&str> {
    match item {
        ResponseItem::FunctionCallOutput { call_id, .. }
        | ResponseItem::ToolSearchOutput { call_id, .. } => call_id.as_deref(),
        ResponseItem::CustomToolCallOutput { call_id, .. } => Some(call_id),
        _ => None,
    }
}

pub(crate) fn is_matching_tool_output(call: &ResponseItem, output: &ResponseItem) -> bool {
    let Some(call_id) = input_call_id(call) else {
        return false;
    };
    output_call_id(output) == Some(call_id)
        && matches!(
            (call, output),
            (
                ResponseItem::FunctionCall { .. } | ResponseItem::LocalShellCall { .. },
                ResponseItem::FunctionCallOutput { .. }
            ) | (
                ResponseItem::CustomToolCall { .. },
                ResponseItem::CustomToolCallOutput { .. }
            ) | (
                ResponseItem::ToolSearchCall { .. },
                ResponseItem::ToolSearchOutput { .. }
            )
        )
}

/// Strip execution details from request copies without rewriting saved history.
pub(crate) fn clear_recorded_tool_calls(items: &mut [Arc<ResponseItem>]) {
    for item in items.iter_mut().filter(|item| {
        item.executed_tool_call_metadata().is_some_and(|metadata| {
            metadata.cell_id.is_some()
                || metadata.executed_tool_calls.is_some()
                || metadata.tool_calls_complete.is_some()
        })
    }) {
        Arc::make_mut(item).clear_executed_tool_calls();
    }
}
