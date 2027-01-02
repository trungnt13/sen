use super::*;
use codex_shell_command::shell_snapshot::SNAPSHOT_BROKERED_UNSET_ENV_PREFIX;
use codex_shell_command::shell_snapshot::SNAPSHOT_BROKERED_VALUE_ENV_PREFIX;
use codex_shell_command::shell_snapshot::build_brokered_credential_exports;
use pretty_assertions::assert_eq;
use std::path::PathBuf;
use std::process::Command;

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
