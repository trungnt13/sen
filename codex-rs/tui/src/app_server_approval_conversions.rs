//! Display labels for environment-scoped MCP servers.

pub(crate) fn mcp_server_label(server_name: &str, environment_id: Option<&str>) -> String {
    match environment_id {
        Some(environment_id) => format!("{server_name} (environment {environment_id})"),
        None => server_name.to_string(),
    }
}
