#![cfg(test)]

use assert_matches::assert_matches;
use clap::error::ErrorKind;
use pretty_assertions::assert_eq;

use super::*;
use crate::ExecServerCli;

fn exec_server_from_args(args: &[&str]) -> ExecServerCommand {
    let cli = ExecServerCli::try_parse_from(
        ["codex-exec-server"]
            .into_iter()
            .chain(args.iter().copied()),
    )
    .expect("parse executor arguments");
    cli.command
}

#[test]
fn exec_server_defaults_preserve_local_and_noise_modes() {
    for args in [
        vec![],
        vec!["--listen", "stdio"],
        vec![
            "--remote",
            "https://registry.example.com",
            "--environment-id",
            "env-1",
        ],
        vec![
            "--remote",
            "https://registry.example.com",
            "--environment-id",
            "env-1",
            "--remote-transport",
            "noise",
            "--use-agent-identity-auth",
        ],
    ] {
        let command = exec_server_from_args(&args);
        assert!(!command.executor_credential_stdin);
        command
            .validate_remote_options()
            .expect("valid existing mode");
    }
}

#[test]
fn remote_forwarder_skips_cloud_config() {
    let mut command = exec_server_from_args(&[
        "forward",
        "--connect",
        "ws://localhost:8765",
        "--remote",
        "https://registry.example.com",
        "--environment-id",
        "env-1",
    ]);
    assert!(!command.should_load_cloud_config());
    command.chatgpt_token_stdin = true;
    assert!(command.validate_remote_options().is_err());
}

#[test]
fn exec_server_parses_executor_credential_options() {
    let args = [
        "--remote",
        "https://registry.example.com",
        "--environment-id",
        "env-1",
    ];
    for options in [
        vec!["--executor-credential-stdin"],
        vec!["--executor-credential-stdin", "--exit-on-stdin-close"],
    ] {
        let options: Vec<_> = args.iter().copied().chain(options).collect();
        let command = exec_server_from_args(&options);
        assert!(command.executor_credential_stdin);
        command
            .validate_remote_options()
            .expect("valid scoped mode");
    }
}

#[test]
fn exec_server_rejects_missing_or_conflicting_remote_options() {
    for (options, expected) in [
        (
            vec!["--executor-credential-stdin", "--use-agent-identity-auth"],
            ErrorKind::ArgumentConflict,
        ),
        (
            vec!["--executor-credential-stdin", "--registration-bearer-stdin"],
            ErrorKind::ArgumentConflict,
        ),
        (
            vec!["--chatgpt-token-stdin", "--executor-credential-stdin"],
            ErrorKind::ArgumentConflict,
        ),
        (
            vec!["--chatgpt-token-stdin", "--registration-bearer-stdin"],
            ErrorKind::ArgumentConflict,
        ),
        (
            vec!["--remote-transport", "unsupported"],
            ErrorKind::InvalidValue,
        ),
    ] {
        let error = ExecServerCli::try_parse_from(
            [
                "codex-exec-server",
                "--remote",
                "https://registry.example.com",
                "--environment-id",
                "env-1",
            ]
            .into_iter()
            .chain(options),
        )
        .expect_err("reject invalid remote arguments");
        assert_eq!(error.kind(), expected);
    }
}

#[test]
fn exec_server_remote_options_require_registration_arguments() {
    for options in [
        vec!["--remote-transport", "noise"],
        vec!["--executor-credential-stdin"],
        vec![
            "--remote",
            "https://registry.example.com",
            "--remote-transport",
            "noise",
        ],
    ] {
        let error = ExecServerCli::try_parse_from(["codex-exec-server"].into_iter().chain(options))
            .expect_err("require remote URL and environment ID");
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
    }
}

#[test]
fn exec_server_forward_parses_shared_remote_options() {
    let cli = ExecServerCli::try_parse_from([
        "codex-exec-server",
        "forward",
        "--connect",
        "ws://127.0.0.1:8765",
        "--remote",
        "https://example.openai.com",
        "--environment-id",
        "env-1",
        "--name",
        "forwarded",
        "--strict-config",
        "--use-agent-identity-auth",
    ])
    .expect("parse forward");
    assert_matches!(cli.command, ExecServerCommand {
        command: Some(ExecServerSubcommand::Forward { connect }),
        remote: Some(remote),
        environment_id: Some(environment_id),
        name: Some(name),
        strict_config: true,
        use_agent_identity_auth: true,
        ..
    } if connect == "ws://127.0.0.1:8765" && remote == "https://example.openai.com" && environment_id == "env-1" && name == "forwarded");
}

#[test]
fn standalone_help_documents_executor_options() {
    use clap::CommandFactory;
    let help = ExecServerCli::command()
        .term_width(80)
        .mut_arg("exit_on_stdin_close", |arg| arg.hide_env_values(true))
        .render_long_help()
        .to_string()
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!(help);
}

#[test]
fn inbound_noise_accepts_remote_websocket_listener() {
    let command = exec_server_from_args(&[
        "--remote",
        "https://registry.example.com",
        "--environment-id",
        "env-1",
        "--listen",
        "ws://0.0.0.0:9001",
    ]);
    assert_eq!(command.listen.as_deref(), Some("ws://0.0.0.0:9001"));
    command.validate_remote_options().unwrap();
}
