use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolSpec;
use std::collections::BTreeMap;

pub(crate) fn create_wait_tool(
    default_output_tokens: usize,
    default_yield_time_ms: u64,
    description_override: Option<&str>,
    parameters_override: Option<&str>,
) -> ToolSpec {
    let properties = BTreeMap::from([
        (
            "cell_id".to_string(),
            JsonSchema::string(Some("Identifier of the running exec cell.".to_string())),
        ),
        (
            "yield_time_ms".to_string(),
            JsonSchema::number(Some(format!(
                "Wait before yielding more output. Defaults to {default_yield_time_ms} ms."
            ))),
        ),
        (
            "max_tokens".to_string(),
            JsonSchema::number(Some(format!(
                "Output token budget for this wait call. Defaults to {default_output_tokens} tokens."
            ))),
        ),
        (
            "terminate".to_string(),
            JsonSchema::boolean(Some(
                "True stops the running exec cell; false or omitted waits for output.".to_string(),
            )),
        ),
    ]);

    let mut spec = ToolSpec::Function(ResponsesApiTool {
        name: codex_code_mode::WAIT_TOOL_NAME.to_string(),
        description: description_override.map(str::to_owned).unwrap_or_else(|| {
            format!(
                "Waits on a yielded `{}` cell and returns new output or completion.\n{}",
                codex_code_mode::PUBLIC_TOOL_NAME,
                codex_code_mode::build_wait_tool_description(
                    default_yield_time_ms,
                    default_output_tokens
                )
                .trim()
            )
        }),
        strict: false,
        parameters: parameters_override
            .and_then(
                |parameters| match codex_tools::parse_catalog_tool_parameters(parameters) {
                    Ok(parameters) => Some(parameters),
                    Err(reason) => {
                        tracing::warn!(
                            tool = codex_code_mode::WAIT_TOOL_NAME,
                            reason,
                            "Invalid catalog tool parameters; using bundled parameters"
                        );
                        None
                    }
                },
            )
            .unwrap_or_else(|| {
                JsonSchema::object(
                    properties,
                    Some(vec!["cell_id".to_string()]),
                    Some(false.into()),
                )
            }),
        output_schema: None,
        defer_loading: None,
    });
    if let ToolSpec::Function(tool) = &mut spec {
        codex_tools::require_wait_reason(&mut tool.parameters);
    }
    spec
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn create_wait_tool_matches_expected_spec() {
        let default_output_tokens = codex_code_mode::DEFAULT_MAX_OUTPUT_TOKENS_PER_EXEC_CALL;
        assert_eq!(
            create_wait_tool(default_output_tokens, codex_code_mode::DEFAULT_EXEC_YIELD_TIME_MS, /*description_override*/ None, /*parameters_override*/ None),
            ToolSpec::Function(ResponsesApiTool {
                name: codex_code_mode::WAIT_TOOL_NAME.to_string(),
                description: format!(
                    "Waits on a yielded `{}` cell and returns new output or completion.\n{}",
                    codex_code_mode::PUBLIC_TOOL_NAME,
                    codex_code_mode::build_wait_tool_description(codex_code_mode::DEFAULT_EXEC_YIELD_TIME_MS, default_output_tokens).trim()
                ),
                strict: false,
                defer_loading: None,
                parameters: JsonSchema::object(
                    BTreeMap::from([( "reason".to_string(), JsonSchema::string(Some(codex_tools::WAIT_REASON_DESCRIPTION.to_string()))),
                        (
                            "cell_id".to_string(),
                            JsonSchema::string(Some(
                                "Identifier of the running exec cell.".to_string()
                            )),
                        ),
                        (
                            "max_tokens".to_string(),
                            JsonSchema::number(Some(format!(
                                "Output token budget for this wait call. Defaults to {default_output_tokens} tokens."
                            ))),
                        ),
                        (
                            "terminate".to_string(),
                            JsonSchema::boolean(Some(
                                "True stops the running exec cell; false or omitted waits for output."
                                    .to_string(),
                            )),
                        ),
                        (
                            "yield_time_ms".to_string(),
                            JsonSchema::number(Some(
                                "Wait before yielding more output. Defaults to 30000 ms."
                                    .to_string(),
                            )),
                        ),
                    ]),
                    Some(vec!["cell_id".to_string(), "reason".to_string()]),
                    Some(false.into()),
                ),
                output_schema: None,
            })
        );
    }
}
