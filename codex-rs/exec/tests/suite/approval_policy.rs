#![cfg(not(target_os = "windows"))]
#![allow(clippy::unwrap_used)]

use core_test_support::responses;
use core_test_support::test_codex_exec::test_codex_exec;

async fn run_exec_with_config(
    config_toml: &str,
    extra_args: &[&str],
) -> anyhow::Result<(String, responses::ResponseMock)> {
    let test = test_codex_exec();
    std::fs::write(test.home_path().join("config.toml"), config_toml)?;

    let server = responses::start_mock_server().await;
    let body = responses::sse(vec![
        responses::ev_response_created("response_1"),
        responses::ev_assistant_message("response_1", "done"),
        responses::ev_completed("response_1"),
    ]);
    let mock = responses::mount_sse_once(&server, body).await;

    let mut cmd = test.cmd_with_server(&server);
    let output = cmd
        .arg("--skip-git-repo-check")
        .args(extra_args)
        .arg("check approval mode")
        .output()?;

    assert!(output.status.success(), "exec run failed: {output:?}");

    Ok((String::from_utf8(output.stderr)?, mock))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_resume_last_without_a_thread_warns_about_ignored_approval_policy()
-> anyhow::Result<()> {
    let (stderr, _) =
        run_exec_with_config("approval_policy = 'on-request'", &["resume", "--last"]).await?;
    assert!(
        stderr.contains("restricted settings were ignored"),
        "{stderr}"
    );
    Ok(())
}
