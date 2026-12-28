#![cfg(test)]

//! Tests network policy persistence and MCP projection.

use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn failed_network_rule_write_keeps_native_denial_in_mcp_policy() -> anyhow::Result<()> {
    const DENIED: &str = "denied.example";
    const GRANTED: &str = "granted.example";
    let home = tempfile::tempdir()?;
    let profile = PermissionProfile::workspace_write();
    let mut network = NetworkProxyConfig {
        enabled: true,
        allow_local_binding: Some(true),
        ..Default::default()
    };
    network.set_allowed_domains(vec![DENIED.to_owned()]);
    let spec = crate::config::NetworkProxySpec::from_config_and_constraints(
        network, /*requirements*/ None, &profile,
    )?;
    let owner = spec.environment_policy();
    let binding = codex_network_proxy::LocalBindingPolicy::DefaultFalse;
    let session = make_session_with_config(|config| {
        config.codex_home = home.path().abs();
        config
            .permissions
            .set_permission_profile(profile.clone())
            .expect("set profile");
        config.permissions.network = None;
    })
    .await?;
    let policy_file = crate::exec_policy::default_policy_path(home.path());
    std::fs::create_dir_all(&policy_file)?;
    for (host, action) in [
        (GRANTED, NetworkPolicyRuleAction::Allow),
        (DENIED, NetworkPolicyRuleAction::Deny),
    ] {
        let mut at_apply = None;
        let error = session
            .persist_network_policy_amendment(
                &NetworkPolicyAmendment {
                    host: host.to_owned(),
                    action,
                },
                &NetworkApprovalContext {
                    host: host.to_owned(),
                    protocol: NetworkApprovalProtocol::Https,
                },
                || at_apply = Some(session.services.exec_policy.current()),
            )
            .await
            .expect_err("a directory cannot be opened for appending a rule");
        assert!(
            matches!(error.downcast_ref::<ExecPolicyUpdateError>(),
                Some(ExecPolicyUpdateError::AppendRule { path, .. }) if path == &policy_file
            ),
            "{error}"
        );
        // With no shared proxy a failed save never notifies.
        assert!(at_apply.is_none());
    }
    let policy = session.services.exec_policy.current();
    let native_domains = crate::config::NetworkProxySpec::for_environment(
        /*controller*/ None, &owner, &profile, &policy, binding,
    )?
    .environment_policy()
    .domains;
    let mcp = crate::config::NetworkProxySpec::mcp_network_policy(
        /*controller*/ None,
        &profile,
        crate::config::McpNetworkRoute {
            target_allows_proxy: false,
            local_binding: binding,
            owner: Some(&owner),
        },
        &profile,
        AskForApproval::OnRequest,
        &policy,
    )?;
    assert_eq!(
        serde_json::to_value(native_domains)?,
        json!({ (DENIED): "deny" })
    );
    assert_eq!(
        (mcp.allowed_domains, mcp.denied_domains),
        (vec![], vec![DENIED.to_owned()])
    );
    Ok(())
}
