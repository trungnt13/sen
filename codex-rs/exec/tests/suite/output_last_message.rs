#![cfg(unix)]

//! Exercise the CLI output path used by automation with a synthetic model response.

use core_test_support::responses;
use core_test_support::test_codex_exec::test_codex_exec;
use pretty_assertions::assert_eq;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn human_output_to_redirected_stdout_prints_one_answer() -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let test = test_codex_exec();
    let server = responses::start_mock_server().await;
    let command = test.cmd_with_server(&server);
    let saved = test.cwd_path().join("stdout");
    for alias in ["/dev/stdout", "/dev/fd/1", "/proc/self/fd/1"] {
        responses::mount_sse_once(
            &server,
            responses::sse(vec![
                responses::ev_response_created("r"),
                responses::ev_assistant_message("m", "done"),
                responses::ev_completed("r"),
            ]),
        )
        .await;
        let output = std::process::Command::new(command.get_program())
            .args(command.get_args())
            .envs(command.get_envs().filter_map(|(k, v)| v.map(|v| (k, v))))
            .current_dir(test.cwd_path())
            .args(["--skip-git-repo-check", "-o", alias, "reply"])
            .stdout(std::fs::File::create(&saved)?)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(std::fs::read(&saved)?, b"done\n", "{alias}");
    }
    Ok(())
}

#[tokio::test]
async fn sigterm_interrupts_a_blocked_last_message_pipe() -> anyhow::Result<()> {
    use tokio::io::AsyncReadExt;

    core_test_support::skip_if_no_network!(Ok(()));
    let test = test_codex_exec();
    let server = responses::start_mock_server().await;
    let message = "z".repeat(2 * 1024 * 1024);
    responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("r"),
            responses::ev_assistant_message("m", &message),
            responses::ev_completed("r"),
        ]),
    )
    .await;
    let cmd = test.cmd_with_server(&server);
    let mut cli = tokio::process::Command::new(cmd.get_program())
        .args(cmd.get_args())
        .envs(cmd.get_envs().filter_map(|(k, v)| v.map(|v| (k, v))))
        .env("RUST_LOG", "off")
        .current_dir(test.cwd_path())
        .args([
            "--skip-git-repo-check",
            "--json",
            "-o",
            "/dev/stderr",
            "reply",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    // JSON events go to /dev/null. Only the last-message write fills stderr.
    let mut prefix = [0; 8192];
    cli.stderr
        .as_mut()
        .expect("stderr is piped")
        .read_exact(&mut prefix)
        .await?;
    assert!(prefix.ends_with(b"zzzz"));
    let pid = cli.id().expect("exec is running").to_string();
    assert!(
        std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()?
            .success()
    );
    let status = tokio::time::timeout(std::time::Duration::from_secs(10), cli.wait()).await??;
    assert_eq!(status.code(), Some(1));
    Ok(())
}
