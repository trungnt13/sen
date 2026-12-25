use super::*;
use crate::exec::ExecCapturePolicy;
use crate::exec::ExecExpiration;
use crate::sandboxing::ExecOptions;
use crate::tools::sandboxing::SandboxAttempt;
use crate::tools::sandboxing::managed_network_for_sandbox_permissions;
use codex_network_proxy::CUSTOM_CA_ENV_KEYS;
use codex_network_proxy::ConfigReloader;
use codex_network_proxy::ConfigReloaderFuture;
use codex_network_proxy::ConfigState;
use codex_network_proxy::NetworkProxy;
use codex_network_proxy::NetworkProxyConfig;
use codex_network_proxy::NetworkProxyConstraints;
use codex_network_proxy::NetworkProxyState;
use codex_network_proxy::PROXY_ACTIVE_ENV_KEY;
use codex_network_proxy::PROXY_ENV_KEYS;
#[cfg(target_os = "macos")]
use codex_network_proxy::PROXY_GIT_SSH_COMMAND_ENV_KEY;
use codex_protocol::config_types::WindowsSandboxLevel;
use codex_protocol::models::PermissionProfile;
use codex_protocol::sandbox::SandboxOverride;
use codex_sandboxing::SandboxManager;
use codex_sandboxing::SandboxSelection;
use codex_sandboxing::SandboxType;
use codex_shell_command::shell_snapshot::SNAPSHOT_BROKERED_UNSET_ENV_PREFIX;
use codex_shell_command::shell_snapshot::SNAPSHOT_BROKERED_VALUE_ENV_PREFIX;
use codex_shell_command::shell_snapshot::build_brokered_credential_exports;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use core_test_support::PathBufExt;
use pretty_assertions::assert_eq;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use tempfile::tempdir;

struct StaticReloader;

impl ConfigReloader for StaticReloader {
    fn source_label(&self) -> String {
        "test config state".to_string()
    }

    fn maybe_reload(&self) -> ConfigReloaderFuture<'_, Option<ConfigState>> {
        Box::pin(async { Ok(None) })
    }

    fn reload_now(&self) -> ConfigReloaderFuture<'_, ConfigState> {
        Box::pin(async { Err(anyhow::anyhow!("force reload is not supported in tests")) })
    }
}

async fn test_network_proxy() -> anyhow::Result<NetworkProxy> {
    test_network_proxy_with_config(NetworkProxyConfig::default()).await
}

async fn test_network_proxy_with_config(
    config: NetworkProxyConfig,
) -> anyhow::Result<NetworkProxy> {
    let state = codex_network_proxy::build_config_state(
        config,
        NetworkProxyConstraints::default(),
        codex_utils_path_uri::Platform::native(),
    )?;
    NetworkProxy::builder()
        .state(Arc::new(NetworkProxyState::with_reloader(
            state,
            Arc::new(StaticReloader),
        )))
        .managed_by_codex(/*managed_by_codex*/ false)
        .http_addr("127.0.0.1:43128".parse()?)
        .socks_addr("127.0.0.1:48081".parse()?)
        .build()
        .await
}

async fn prepare_proxy_capture(
    cwd: &AbsolutePathBuf,
    proxy: &NetworkProxy,
    environment_id: Option<&str>,
) -> codex_protocol::error::Result<crate::sandboxing::PreparedLocalExecRequest> {
    crate::exec::build_exec_request(
        crate::exec::ExecParams {
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                r#"printf '%s' "${CODEX_NETWORK_PROXY_CREDENTIAL_BROKER_ACTIVE:-unset}""#.into(),
            ],
            cwd: cwd.clone(),
            env: HashMap::new(),
            network: Some(proxy.clone()),
            network_environment_id: environment_id.map(str::to_owned),
            expiration: ExecExpiration::DefaultTimeout,
            capture_policy: ExecCapturePolicy::ShellTool,
            sandbox_permissions: SandboxPermissions::UseDefault,
            windows_sandbox_level: WindowsSandboxLevel::Disabled,
            justification: None,
            arg0: None,
        },
        &PermissionProfile::read_only(),
        cwd,
        &[],
        &None,
        &None,
        SandboxType::None,
        /*use_legacy_landlock*/ false,
    )
    .await
}

#[tokio::test]
async fn capture_reports_proxy_setup_errors_for_the_requested_environment() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let cwd = AbsolutePathBuf::from_absolute_path(dir.path())?;
    let proxy = test_network_proxy().await?.for_execution(
        "owner",
        "capture",
        "test-token".into(),
        /*environment_policy*/ None,
        /*fallback_policy_decider*/ None,
    )?;
    let error = prepare_proxy_capture(&cwd, &proxy, Some("other"))
        .await
        .expect_err("a proxy scoped to owner must reject other");
    assert!(matches!(
        error.details(),
        codex_protocol::error::CodexErrorDetails::Io(_)
    ));
    assert_eq!(
        error.to_string(),
        "failed to prepare network proxy for environment `other`: execution-scoped network proxy belongs to environment `owner`, not `other`"
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn capture_preserves_the_proxy_environment_bound_by_build_exec_request() -> anyhow::Result<()>
{
    let dir = tempdir()?;
    let cwd = AbsolutePathBuf::from_absolute_path(dir.path())?;
    let proxy = test_network_proxy_with_config(NetworkProxyConfig {
        enabled: true,
        ..Default::default()
    })
    .await?;
    let before_reload = prepare_proxy_capture(&cwd, &proxy, /*environment_id*/ None).await?;
    let mut config = proxy.current_cfg().await?;
    config.set_credential_broker_enabled(/*enabled*/ true);
    proxy
        .replace_config_state(codex_network_proxy::build_config_state(
            config,
            Default::default(),
            codex_utils_path_uri::Platform::native(),
        )?)
        .await?;
    let after_reload = prepare_proxy_capture(&cwd, &proxy, /*environment_id*/ None).await?;
    for (request, expected) in [(before_reload, "unset"), (after_reload, "1")] {
        let output = crate::sandboxing::execute_env(
            request.into_exec_request(),
            /*stdout_stream*/ None,
        )
        .await?;
        assert_eq!(
            (output.exit_code, output.stdout.text.as_str()),
            (0, expected)
        );
    }
    Ok(())
}

#[tokio::test]
async fn explicit_escalation_prepares_exec_without_managed_network() -> anyhow::Result<()> {
    let proxy = test_network_proxy().await?;
    let dir = tempdir().expect("create temp dir");
    let command_cwd = dir.path().join("command").abs();
    let native_sandbox_policy_cwd = dir.path().join("sandbox-policy").abs();
    let mut env = HashMap::from([("CUSTOM_ENV".to_string(), "kept".to_string())]);
    proxy.apply_to_env(&mut env);

    let command = codex_sandboxing::SandboxCommand {
        program: "/bin/echo".into(),
        args: vec!["ok".to_string()],
        cwd: PathUri::from_abs_path(&command_cwd),
        env: exec_env_for_sandbox_permissions(&env, SandboxPermissions::RequireEscalated),
        managed_network: None,
        additional_permissions: None,
    };
    assert_eq!(command.cwd, PathUri::from_abs_path(&command_cwd));
    let sandbox_policy_cwd = PathUri::from_abs_path(&native_sandbox_policy_cwd);
    let options = ExecOptions {
        expiration: ExecExpiration::DefaultTimeout,
        capture_policy: ExecCapturePolicy::ShellTool,
    };
    let permissions = PermissionProfile::Disabled;
    let manager = SandboxManager::new();
    let attempt = SandboxAttempt {
        sandbox_override: SandboxOverride::NoOverride,
        local_selection: SandboxSelection::Explicit(SandboxType::None),
        sandbox_requested: false,
        permissions: &permissions,
        exec_server_permissions: &permissions,
        enforce_managed_network: false,
        manager: &manager,
        sandbox_cwd: &sandbox_policy_cwd,
        workspace_roots: std::slice::from_ref(&sandbox_policy_cwd),
        sandbox_exe: None,
        use_legacy_landlock: false,
        windows_sandbox_type: SandboxType::None,
        windows_sandbox_level: WindowsSandboxLevel::Disabled,
        network_denial_cancellation_token: None,
        network_proxy: None,
    };

    let exec_request = attempt
        .env_for(
            command,
            options,
            managed_network_for_sandbox_permissions(
                Some(&proxy),
                SandboxPermissions::RequireEscalated,
            ),
            /*environment_id*/ None,
        )
        .await
        .expect("prepare exec request");

    assert_eq!(*exec_request.cwd(), PathUri::from_abs_path(&command_cwd));
    assert_eq!(
        *exec_request.sandbox_policy_cwd(),
        PathUri::from_abs_path(&native_sandbox_policy_cwd)
    );
    assert!(!exec_request.has_network_proxy());
    for key in PROXY_ENV_KEYS {
        assert_eq!(exec_request.env().get(*key), None, "{key} should be unset");
    }
    for key in CUSTOM_CA_ENV_KEYS {
        assert_eq!(exec_request.env().get(key), None, "{key} should be unset");
    }
    #[cfg(target_os = "macos")]
    assert_eq!(exec_request.env().get(PROXY_GIT_SSH_COMMAND_ENV_KEY), None);
    assert_eq!(
        exec_request.env().get("CUSTOM_ENV"),
        Some(&"kept".to_string())
    );

    Ok(())
}

#[test]
fn explicit_escalation_preserves_user_ca_env() {
    let env = HashMap::from([
        (PROXY_ACTIVE_ENV_KEY.to_string(), "1".to_string()),
        (
            "SSL_CERT_FILE".to_string(),
            "/tmp/custom-ca.pem".to_string(),
        ),
    ]);

    let env = exec_env_for_sandbox_permissions(&env, SandboxPermissions::RequireEscalated);

    assert_eq!(
        env.get("SSL_CERT_FILE"),
        Some(&"/tmp/custom-ca.pem".to_string())
    );
}

#[cfg(unix)]
#[test]
fn runtime_path_prepends_records_runtime_path_prepend() {
    let mut env = HashMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]);
    let mut runtime_path_prepends = RuntimePathPrepends::default();

    runtime_path_prepends.prepend(&mut env, PathBuf::from("/package/codex-path").as_path());

    assert_eq!(
        env.get("PATH").map(String::as_str),
        Some("/package/codex-path:/usr/bin:/bin"),
        "runtime PATH prepend should update the live exec environment"
    );
    assert_eq!(
        runtime_path_prepends.entries,
        vec!["/package/codex-path"],
        "runtime PATH prepend should be recorded for snapshot replay"
    );
}

#[cfg(unix)]
#[test]
fn runtime_path_prepends_drops_empty_path_entries() {
    let mut env = HashMap::from([(
        "PATH".to_string(),
        ":/usr/bin:/package/codex-path::/bin:".to_string(),
    )]);
    let mut runtime_path_prepends = RuntimePathPrepends::default();

    runtime_path_prepends.prepend(&mut env, PathBuf::from("/package/codex-path").as_path());

    assert_eq!(
        env.get("PATH").map(String::as_str),
        Some("/package/codex-path:/usr/bin:/bin"),
        "empty PATH entries should be dropped instead of preserving current-directory lookup"
    );
    assert_eq!(
        runtime_path_prepends.entries,
        vec!["/package/codex-path"],
        "deduped runtime PATH prepend should still be recorded once"
    );
}

#[cfg(unix)]
#[test]
fn runtime_path_prepends_ignores_empty_path_entry() {
    let mut env = HashMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]);
    let mut runtime_path_prepends = RuntimePathPrepends::default();

    runtime_path_prepends.prepend(&mut env, PathBuf::new().as_path());

    assert_eq!(
        env.get("PATH").map(String::as_str),
        Some("/usr/bin:/bin"),
        "empty runtime PATH prepend should leave PATH unchanged"
    );
    assert_eq!(
        runtime_path_prepends,
        RuntimePathPrepends::default(),
        "empty runtime PATH prepend should not be recorded for snapshot replay"
    );
}

#[test]
fn explicit_escalation_keeps_user_proxy_env_without_codex_marker() {
    let env = HashMap::from([
        (
            "HTTP_PROXY".to_string(),
            "http://user.proxy:8080".to_string(),
        ),
        ("CUSTOM_ENV".to_string(), "kept".to_string()),
    ]);

    let env = exec_env_for_sandbox_permissions(&env, SandboxPermissions::RequireEscalated);

    assert_eq!(
        env.get("HTTP_PROXY"),
        Some(&"http://user.proxy:8080".to_string())
    );
    assert_eq!(env.get("CUSTOM_ENV"), Some(&"kept".to_string()));
}

#[test]
fn brokered_credential_exports_stop_when_startup_makes_credential_readonly() {
    let copy_key = format!("{SNAPSHOT_BROKERED_VALUE_ENV_PREFIX}OPENAI_API_KEY");
    let env = HashMap::from([(copy_key.clone(), "dummy-openai-key".to_string())]);
    let restore = build_brokered_credential_exports(&env, /*remove_copies*/ true);

    let unset_output = Command::new("/bin/bash")
        .args([
            "-c",
            &format!(
                "unset OPENAI_API_KEY\n{restore}\nprintf '%s|%s' \"${{OPENAI_API_KEY-unset}}\" \"${{{copy_key}-unset}}\""
            ),
        ])
        .env(&copy_key, "dummy-openai-key")
        .output()
        .expect("run unset credential probe");
    assert!(
        unset_output.status.success(),
        "unset credential probe failed: {unset_output:?}"
    );
    assert_eq!(String::from_utf8_lossy(&unset_output.stdout), "unset|unset");

    let empty_output = Command::new("/bin/bash")
        .args([
            "-c",
            &format!(
                "OPENAI_API_KEY=\n{restore}\nprintf '%s|%s' \"$OPENAI_API_KEY\" \"${{{copy_key}-unset}}\""
            ),
        ])
        .env(&copy_key, "dummy-openai-key")
        .output()
        .expect("run empty credential probe");
    assert!(
        empty_output.status.success(),
        "empty credential probe failed: {empty_output:?}"
    );
    assert_eq!(String::from_utf8_lossy(&empty_output.stdout), "|unset");

    let unchanged_output = Command::new("/bin/bash")
        .args([
            "-c",
            &format!(
                "readonly OPENAI_API_KEY=dummy-openai-key\n{restore}\nprintf '%s|%s' \"$OPENAI_API_KEY\" \"${{{copy_key}-unset}}\""
            ),
        ])
        .env(&copy_key, "dummy-openai-key")
        .output()
        .expect("run unchanged readonly credential probe");
    assert!(
        unchanged_output.status.success(),
        "unchanged readonly credential probe failed: {unchanged_output:?}"
    );
    assert_eq!(
        String::from_utf8_lossy(&unchanged_output.stdout),
        "dummy-openai-key|unset"
    );

    let xtrace_output = Command::new("/bin/bash")
        .args([
            "-c",
            &format!(
                "OPENAI_API_KEY=real-openai-key\nset -x\n{restore}\nset +x\nprintf '%s|%s' \"$OPENAI_API_KEY\" \"${{{copy_key}-unset}}\""
            ),
        ])
        .env(&copy_key, "dummy-openai-key")
        .output()
        .expect("run xtrace credential probe");
    assert!(
        xtrace_output.status.success(),
        "xtrace credential probe failed: {xtrace_output:?}"
    );
    assert_eq!(
        String::from_utf8_lossy(&xtrace_output.stdout),
        "dummy-openai-key|unset"
    );
    assert!(!String::from_utf8_lossy(&xtrace_output.stderr).contains("real-openai-key"));

    let unset_marker_key = format!("{SNAPSHOT_BROKERED_UNSET_ENV_PREFIX}OPENAI_API_KEY");
    let unset_env = HashMap::from([(unset_marker_key.clone(), "1".to_string())]);
    let unset_restore = build_brokered_credential_exports(&unset_env, /*remove_copies*/ true);
    let readonly_empty_output = Command::new("/bin/bash")
        .args([
            "-c",
            &format!(
                "readonly OPENAI_API_KEY=\n{unset_restore}\nprintf '%s|%s' \"$OPENAI_API_KEY\" \"${{{unset_marker_key}-unset}}\""
            ),
        ])
        .env(&unset_marker_key, "1")
        .output()
        .expect("run readonly empty credential probe");
    assert!(
        readonly_empty_output.status.success(),
        "readonly empty credential probe failed: {readonly_empty_output:?}"
    );
    assert_eq!(
        String::from_utf8_lossy(&readonly_empty_output.stdout),
        "|unset"
    );

    let output = Command::new("/bin/bash")
        .args([
            "-c",
            &format!("readonly OPENAI_API_KEY=real-openai-key\n{restore}\nprintf should-not-run"),
        ])
        .env(copy_key, "dummy-openai-key")
        .output()
        .expect("run readonly credential probe");

    assert!(!output.status.success(), "command unexpectedly succeeded");
    assert!(
        output.stdout.is_empty(),
        "protected command unexpectedly ran"
    );
}
