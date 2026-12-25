use anyhow::Result;
use codex_core::TurnInputRequest;
#[cfg(unix)]
use codex_core::config::Constrained;
#[cfg(unix)]
use codex_core::shell::get_shell_by_model_provided_path;
use codex_features::Feature;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::Settings;
#[cfg(unix)]
use codex_protocol::config_types::TrustLevel;
use codex_protocol::models::PermissionProfile;
#[cfg(unix)]
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ExecCommandEndEvent;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::user_input::UserInput;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::ev_response_created;
#[cfg(unix)]
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
#[cfg(unix)]
use core_test_support::skip_if_remote;
#[cfg(unix)]
use core_test_support::test_codex::TestCodexBuilder;
use core_test_support::test_codex::TestCodexHarness;
use core_test_support::test_codex::local_requests;
use core_test_support::test_codex::test_codex;
use core_test_support::test_codex::turn_permission_fields;
use core_test_support::wait_for_event;
use core_test_support::wait_for_event_match;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use tokio::fs;
use tokio::time::Duration;
use tokio::time::Instant;
use tokio::time::sleep;

async fn wait_for_file_contents(path: &Path, expected: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match fs::read_to_string(path).await {
            Ok(contents) if contents == expected => return Ok(()),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }

        if Instant::now() >= deadline {
            anyhow::bail!("timed out waiting for file {}", path.display());
        }

        sleep(Duration::from_millis(25)).await;
    }
}

async fn run_tool_turn_on_harness(
    harness: &TestCodexHarness,
    prompt: &str,
    call_id: &str,
    tool_name: &str,
    args: serde_json::Value,
) -> Result<ExecCommandEndEvent> {
    let responses = vec![
        sse(vec![
            ev_response_created("resp-1"),
            ev_function_call(call_id, tool_name, &serde_json::to_string(&args)?),
            ev_completed("resp-1"),
        ]),
        sse(vec![
            ev_response_created("resp-2"),
            ev_assistant_message("msg-1", "done"),
            ev_completed("resp-2"),
        ]),
    ];
    mount_sse_sequence(harness.server(), responses).await;

    let test = harness.test();
    let codex = test.codex.clone();
    let session_model = test.session_configured.model.clone();
    let cwd = test.config.cwd.clone();
    let (sandbox_policy, permission_profile) =
        turn_permission_fields(PermissionProfile::Disabled, cwd.as_path());
    codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: prompt.into(),
                text_elements: Vec::new(),
            }])
            .with_thread_settings(ThreadSettingsOverrides {
                environments: Some(local_requests(cwd)),
                approval_policy: Some(AskForApproval::Never),
                sandbox_policy: Some(sandbox_policy),
                permission_profile,
                collaboration_mode: Some(CollaborationMode {
                    mode: ModeKind::Default,
                    settings: Settings {
                        model: session_model,
                        reasoning_effort: None,
                        developer_instructions: None,
                    },
                }),
                ..Default::default()
            }),
        )
        .await?;

    wait_for_event_match(&codex, |ev| match ev {
        EventMsg::ExecCommandBegin(ev) if ev.call_id == call_id => Some(ev.clone()),
        _ => None,
    })
    .await;
    let mut end = None;
    let mut turn_completed = false;
    // The tool can return before its background watcher emits command-end.
    while end.is_none() || !turn_completed {
        match wait_for_event(&codex, |_| true).await {
            EventMsg::ExecCommandEnd(ev) if ev.call_id == call_id => end = Some(ev),
            EventMsg::TurnComplete(_) => turn_completed = true,
            _ => {}
        }
    }
    Ok(end.expect("command-end should have arrived before completing the wait"))
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

#[cfg(unix)]
fn shell_snapshot_v2_prewarm_builder(profile_home: &Path) -> TestCodexBuilder {
    let configured_home = profile_home.to_string_lossy().into_owned();
    let shell = get_shell_by_model_provided_path(&PathBuf::from("/bin/bash"));
    test_codex()
        .with_user_shell(shell)
        .with_config(move |config| {
            config
                .features
                .enable(Feature::UnifiedExec)
                .expect("test config should enable unified exec");
            config
                .features
                .enable(Feature::ShellSnapshotV2)
                .expect("test config should enable in-memory snapshots");
            config
                .permissions
                .set_permission_profile(PermissionProfile::Disabled)
                .expect("test config should allow unrestricted permissions");
            config
                .permissions
                .shell_environment_policy
                .ignore_default_excludes = false;
            config.permissions.shell_environment_policy.r#set =
                HashMap::from([("HOME".to_string(), configured_home)]);
        })
}

#[cfg(unix)]
async fn run_no_shell_turn(harness: &TestCodexHarness) -> Result<()> {
    let response = mount_sse_once(
        harness.server(),
        sse(vec![
            ev_response_created("no-shell"),
            ev_assistant_message("done", "done"),
            ev_completed("no-shell"),
        ]),
    )
    .await;
    let codex = &harness.test().codex;
    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "hello".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    wait_for_event(codex, |event| {
        assert!(
            !matches!(event, EventMsg::ExecApprovalRequest(_) | EventMsg::Error(_)),
            "unexpected event: {event:?}"
        );
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    response.single_request();
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_snapshot_v2_returns_before_inherited_output_closes() -> Result<()> {
    use std::io::Write;

    skip_if_remote!(Ok(()), "tests the local executor's inherited output pipes");
    let profile_home = tempfile::tempdir()?;
    let gate_path = profile_home.path().join("output-gate");
    let status = std::process::Command::new("mkfifo")
        .arg(&gate_path)
        .status()?;
    anyhow::ensure!(status.success(), "failed to create output gate");
    let mut gate = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&gate_path)?;
    let harness = TestCodexHarness::with_auto_env_builder(shell_snapshot_v2_prewarm_builder(
        profile_home.path(),
    ))
    .await?;

    // The foreground shell exits, but its descendant retains stdout until we release the FIFO.
    // Wait for the public command-end and turn-complete notifications, not polled process state.
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        run_tool_turn_on_harness(
            &harness,
            "run a command whose descendant retains stdout",
            "inherited-output",
            "exec_command",
            json!({
                "cmd": "(read -r release < \"$HOME/output-gate\") & printf 'foreground output'; exit 7",
                "yield_time_ms": 30_000,
                "tty": false,
            }),
        ),
    )
    .await;

    // Release the descendant even when completion timed out on the broken path.
    gate.write_all(b"release\n")?;
    harness.test().codex.shutdown_and_wait().await?;
    let end =
        result.expect("tool response should complete before the inherited pipe is released")?;
    assert_eq!(
        (end.exit_code, end.aggregated_output),
        (7, "foreground output".to_string()),
    );
    let output = harness.function_call_stdout("inherited-output").await;
    assert!(output.contains("Process exited with code 7"), "{output}");
    assert!(
        !output.contains("Process running with session ID"),
        "{output}"
    );
    assert!(output.ends_with("foreground output"), "{output}");
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_snapshot_v2_warms_without_blocking_the_model() -> Result<()> {
    skip_if_remote!(Ok(()), "profile fixture uses a host-local HOME directory");
    let profile_home = tempfile::tempdir()?;
    fs::write(
        profile_home.path().join(".bashrc"),
        "profile_helper() { printf helper; }\nprintf x >> \"$HOME/captures\"\nwhile [ ! -f \"$HOME/ready\" ]; do /bin/sleep 0.01; done\nexport PROFILE_SECRET=secret\n",
    )
    .await?;
    let harness = TestCodexHarness::with_auto_env_builder(shell_snapshot_v2_prewarm_builder(
        profile_home.path(),
    ))
    .await?;

    // The model can finish a text-only turn while the profile is still blocked.
    run_no_shell_turn(&harness).await?;
    wait_for_file_contents(&profile_home.path().join("captures"), "x").await?;
    fs::write(profile_home.path().join("ready"), "").await?;

    let end = run_tool_turn_on_harness(
        &harness,
        "use the prewarmed in-memory shell snapshot",
        "shell-snapshot-v2-prewarm",
        "exec_command",
        json!({
            "cmd": "profile_helper; printf '|%s' \"${PROFILE_SECRET-missing}\"",
            "yield_time_ms": 1_000,
        }),
    )
    .await?;

    assert_eq!(end.exit_code, 0);
    assert!(
        harness
            .function_call_stdout("shell-snapshot-v2-prewarm")
            .await
            .trim()
            .ends_with("helper|missing")
    );
    assert_eq!(
        fs::read_to_string(profile_home.path().join("captures")).await?,
        "x"
    );
    assert!(!harness.test().home.path().join("shell_snapshots").exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_snapshot_v2_recovers_after_failed_prewarm() -> Result<()> {
    skip_if_remote!(Ok(()), "prewarming is local-only");
    let profile_home = tempfile::tempdir()?;
    let profile = profile_home.path().join(".bashrc");
    fs::write(&profile, "printf x > \"$HOME/failed\"\nexit 7\n").await?;
    let bash_env = profile.to_string_lossy().into_owned();
    let builder =
        shell_snapshot_v2_prewarm_builder(profile_home.path()).with_config(move |config| {
            // Ordinary login-shell fallback must read the same profile, so the output
            // distinguishes a recovered, filtered snapshot from an unfiltered fallback.
            let policy = &mut config.permissions.shell_environment_policy;
            policy.r#set.insert("BASH_ENV".to_string(), bash_env);
        });
    let harness = TestCodexHarness::with_auto_env_builder(builder).await?;
    run_no_shell_turn(&harness).await?;
    wait_for_file_contents(&profile_home.path().join("failed"), "x").await?;

    // Replace the file rather than modifying the failed capture's open script.
    let repaired = profile_home.path().join("repaired");
    fs::write(
        &repaired,
        "printf x >> \"$HOME/captures\"\nprofile_helper() { printf recovered; }\nexport PROFILE_SECRET=secret\n",
    ).await?;
    fs::rename(repaired, profile).await?;
    for call_id in ["after-failed-prewarm", "reuse-recovered-snapshot"] {
        let end = run_tool_turn_on_harness(
            &harness,
            "use the recovered snapshot",
            call_id,
            "exec_command",
            json!({"cmd": "profile_helper; printf '|%s' \"${PROFILE_SECRET-missing}\""}),
        )
        .await?;
        assert_eq!(end.exit_code, 0);
        let output = harness.function_call_stdout(call_id).await;
        assert!(output.trim().ends_with("recovered|missing"));
    }
    assert_eq!(
        fs::read_to_string(profile_home.path().join("captures")).await?,
        "x"
    );
    harness.test().codex.shutdown_and_wait().await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_snapshot_v2_prewarm_preserves_the_sandbox() -> Result<()> {
    skip_if_remote!(Ok(()), "profile fixture uses a host-local HOME directory");
    let profile_home = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let forbidden = outside.path().join("profile-write");
    let writable_home = profile_home.path().to_path_buf().try_into()?;
    let forbidden_path = forbidden.to_string_lossy().into_owned();
    fs::write(
        profile_home.path().join(".bashrc"),
        "(printf escaped > \"$OUTSIDE\") 2>/dev/null\nprintf done > \"$HOME/captures\"\n",
    )
    .await?;
    let builder =
        shell_snapshot_v2_prewarm_builder(profile_home.path()).with_config(move |config| {
            config
                .permissions
                .set_permission_profile(PermissionProfile::workspace_write_with(
                    std::slice::from_ref(&writable_home),
                    NetworkSandboxPolicy::Restricted,
                    /*exclude_tmpdir_env_var*/ true,
                    /*exclude_slash_tmp*/ true,
                ))
                .expect("set sandboxed permissions");
            config
                .permissions
                .shell_environment_policy
                .r#set
                .insert("OUTSIDE".to_string(), forbidden_path);
            let rules = config.codex_home.join("rules");
            std::fs::create_dir_all(&rules).expect("create rules directory");
            std::fs::write(
                rules.join("default.rules"),
                "prefix_rule(pattern=[\"true\"], decision=\"allow\")\n",
            )
            .expect("allow the former warm-up sentinel");
        });
    let harness = TestCodexHarness::with_auto_env_builder(builder).await?;
    run_no_shell_turn(&harness).await?;
    wait_for_file_contents(&profile_home.path().join("captures"), "done").await?;
    harness.test().codex.shutdown_and_wait().await?;
    assert!(
        !forbidden.exists(),
        "profile startup must stay sandboxed even when true is allowed"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_snapshot_v2_prewarm_stops_on_shutdown() -> Result<()> {
    skip_if_remote!(Ok(()), "profile fixture uses a host-local HOME directory");
    let profile_home = tempfile::tempdir()?;
    fs::write(
        profile_home.path().join(".bashrc"),
        "printf '%s' \"$$\" > \"$HOME/pid\"\nprintf x > \"$HOME/captures\"\nwhile :; do /bin/sleep 0.01; done\n",
    ).await?;
    let harness = TestCodexHarness::with_auto_env_builder(shell_snapshot_v2_prewarm_builder(
        profile_home.path(),
    ))
    .await?;
    run_no_shell_turn(&harness).await?;
    wait_for_file_contents(&profile_home.path().join("captures"), "x").await?;
    let pid = fs::read_to_string(profile_home.path().join("pid")).await?;

    let codex = &harness.test().codex;
    codex.submit(Op::Shutdown {}).await?;
    wait_for_event(codex, |event| matches!(event, EventMsg::ShutdownComplete)).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while tokio::process::Command::new("/bin/kill")
            .args(["-0", &pid])
            .output()
            .await?
            .status
            .success()
        {
            sleep(Duration::from_millis(25)).await;
        }
        anyhow::Ok(())
    })
    .await??;
    Ok(())
}

#[cfg(unix)]
#[test_case::test_case(|config| {
    config.active_project.trust_level = Some(TrustLevel::Untrusted);
    config.permissions.approval_policy = Constrained::allow_any(AskForApproval::UnlessTrusted);
}; "untrusted")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_snapshot_v2_prewarm_skips_ineligible_sessions(
    configure: fn(&mut codex_core::config::Config),
) -> Result<()> {
    skip_if_remote!(Ok(()), "profile fixture uses a host-local HOME directory");
    let profile_home = tempfile::tempdir()?;
    fs::write(
        profile_home.path().join(".bashrc"),
        "printf x > \"$HOME/captures\"\n",
    )
    .await?;
    let builder = shell_snapshot_v2_prewarm_builder(profile_home.path()).with_config(configure);
    let harness = TestCodexHarness::with_auto_env_builder(builder).await?;
    run_no_shell_turn(&harness).await?;
    harness.test().codex.shutdown_and_wait().await?;
    assert!(!profile_home.path().join("captures").exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_snapshot_v2_filters_profile_secrets_without_creating_files() -> Result<()> {
    skip_if_remote!(Ok(()), "profile fixture uses a host-local HOME directory");
    let profile_home = tempfile::tempdir()?;
    fs::write(
        profile_home.path().join(".bashrc"),
        "printf x >> \"$HOME/captures\"\nexport PATH=\"$HOME/profile-bin:$PATH\"\nexport PROFILE_ALLOWED=profile\nexport PROFILE_SECRET=secret\nprofile_helper() { printf helper; }\n",
    )
    .await?;
    fs::write(
        profile_home.path().join(".bash_profile"),
        "export PROFILE_SECRET=secret\n",
    )
    .await?;
    let configured_home = profile_home.path().to_string_lossy().into_owned();
    let shell = get_shell_by_model_provided_path(&PathBuf::from("/bin/sh"));
    let builder = test_codex()
        .with_user_shell(shell)
        .with_config(move |config| {
            config
                .features
                .enable(Feature::UnifiedExec)
                .expect("test config should enable unified exec");
            config
                .features
                .enable(Feature::ShellSnapshotV2)
                .expect("test config should enable in-memory snapshots");
            config
                .permissions
                .shell_environment_policy
                .ignore_default_excludes = false;
            config.permissions.shell_environment_policy.r#set = HashMap::from([
                ("HOME".to_string(), configured_home),
                ("PROFILE_ALLOWED".to_string(), "policy".to_string()),
            ]);
        });
    let harness = TestCodexHarness::with_auto_env_builder(builder).await?;

    for attempt in 0..2 {
        let end = run_tool_turn_on_harness(
            &harness,
            "run an in-memory shell snapshot",
            &format!("shell-snapshot-v2-{attempt}"),
            "exec_command",
            json!({
                "cmd": "profile_helper; case \":$PATH:\" in *\":$HOME/profile-bin:\"*) printf '|path';; *) printf '|missing';; esac; printf '|%s|%s' \"$PROFILE_ALLOWED\" \"${PROFILE_SECRET-missing}\"",
                "shell": "/bin/bash",
                "yield_time_ms": 1_000,
            }),
        )
        .await?;

        assert_eq!(end.exit_code, 0);
        assert_eq!(
            normalize_newlines(&end.aggregated_output).trim(),
            "helper|path|policy|missing"
        );
    }

    assert_eq!(
        fs::read_to_string(profile_home.path().join("captures")).await?,
        "x"
    );
    assert!(!harness.test().home.path().join("shell_snapshots").exists());
    Ok(())
}
