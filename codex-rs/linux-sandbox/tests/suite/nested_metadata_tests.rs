//! Mounts for writable roots must preserve read-only metadata protections.

use super::LONG_TIMEOUT_MS;
use super::create_env_from_core_vars;
use super::run_cmd_result_with_cwd_and_writable_roots;
use super::run_cmd_result_with_permission_profile_for_cwd;
use super::should_skip_bwrap_tests;
use codex_protocol::intersect_effective_permission_profiles;
use codex_protocol::models::AdditionalPermissionProfile;
use codex_protocol::models::FileSystemPermissions;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::FileSystemSpecialPath;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_sandboxing::policy_transforms::effective_permission_profile;
use codex_utils_absolute_path::AbsolutePathBuf;
use pretty_assertions::assert_eq;

enum RootLayout {
    Directory,
    Symlink,
}

#[test_case::test_case(RootLayout::Directory, ""; "home_cwd")]
#[test_case::test_case(RootLayout::Directory, ".codex/visualizations/thread"; "visualization_cwd")]
#[test_case::test_case(RootLayout::Symlink, ""; "symlink_home_cwd")]
#[test_case::test_case(RootLayout::Symlink, ".codex/visualizations/thread"; "symlink_visualization_cwd")]
#[tokio::test]
async fn sandbox_starts_with_nested_writable_metadata(layout: RootLayout, relative_cwd: &str) {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let home =
        AbsolutePathBuf::from_absolute_path(temp.path().join("home")).expect("absolute home");
    match layout {
        RootLayout::Directory => std::fs::create_dir(&home).expect("create home"),
        RootLayout::Symlink => {
            let target = temp.path().join("real-home");
            std::fs::create_dir(&target).expect("create real home");
            std::os::unix::fs::symlink(target, &home).expect("create home alias");
        }
    }
    let codex_home = home.join(".codex");
    let visualization = codex_home.join("visualizations/thread");
    std::fs::create_dir_all(&visualization).expect("create visualization directory");
    let protected_file = codex_home.join("config.toml");
    std::fs::write(&protected_file, "unchanged").expect("write protected config");

    let mut entries = vec![
        FileSystemSandboxEntry::new(
            FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            FileSystemAccessMode::Read,
        ),
        FileSystemSandboxEntry::new(home.clone().into(), FileSystemAccessMode::Write),
        FileSystemSandboxEntry::new(codex_home.clone().into(), FileSystemAccessMode::Read),
        FileSystemSandboxEntry::new(visualization.clone().into(), FileSystemAccessMode::Write),
    ];
    // Remote clients expand generated workspace metadata rules to concrete
    // paths, including paths that do not yet exist on the executor.
    for name in [".git", ".agents", ".codex", ".aws"] {
        entries.push(FileSystemSandboxEntry::skip_missing_path(
            visualization.join(name).into(),
            FileSystemAccessMode::Read,
        ));
    }
    let permission_profile = PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::restricted(entries),
        NetworkSandboxPolicy::Enabled,
    );
    let script = r#"
set -eu
workspace="$1"
visualization="$2"
printf home > "$workspace/allowed.txt"
printf visualization > "$visualization/allowed.txt"
if (rm "$workspace") 2>/dev/null; then
    exit 13
fi
if (printf changed > "$workspace/.codex/config.toml") 2>/dev/null; then
    exit 10
fi
if (touch "$workspace/.codex/forbidden.txt") 2>/dev/null; then
    exit 11
fi
for name in .git .agents .codex .aws; do
    test -d "$visualization/$name"
    if (touch "$visualization/$name/forbidden.txt") 2>/dev/null; then
        exit 12
    fi
done
printf nested-metadata-protected
"#;
    let output = run_cmd_result_with_permission_profile_for_cwd(
        &[
            "/bin/sh",
            "-c",
            script,
            "nested-metadata-test",
            home.to_str().expect("UTF-8 home"),
            visualization
                .to_str()
                .expect("UTF-8 visualization directory"),
        ],
        home.join(relative_cwd),
        permission_profile,
        create_env_from_core_vars(),
        LONG_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
    )
    .await
    .expect("nested writable root should start under bubblewrap");

    assert_eq!(
        (output.exit_code, output.stdout.text, output.stderr.text),
        (0, "nested-metadata-protected".to_string(), String::new())
    );
    for (path, expected) in [
        (home.join("allowed.txt"), "home"),
        (visualization.join("allowed.txt"), "visualization"),
        (protected_file, "unchanged"),
    ] {
        assert_eq!(std::fs::read_to_string(path).expect("read file"), expected);
    }
    for name in [".git", ".agents", ".codex", ".aws"] {
        assert!(
            !visualization.join(name).exists(),
            "temporary {name} mountpoint should be cleaned up"
        );
    }
}

#[test_case::test_case(RootLayout::Directory; "direct")]
#[test_case::test_case(RootLayout::Symlink; "alias_outside_writable_roots")]
#[tokio::test]
async fn workspace_write_protects_resolved_gitdir_in_another_writable_root(layout: RootLayout) {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    // Roots at the same depth keep the workspace mount before the additional writable root.
    let workspace = temp.path().join("workspace");
    let writable = temp.path().join("writable");
    let gitdir = writable.join("gitdir");
    std::fs::create_dir(&workspace).expect("create workspace");
    std::fs::create_dir_all(gitdir.join("hooks")).expect("create Git hooks directory");
    let pointer_target = match layout {
        RootLayout::Directory => gitdir.clone(),
        RootLayout::Symlink => {
            let aliases = temp.path().join("readonly-aliases");
            std::fs::create_dir(&aliases).expect("create aliases directory");
            let alias = aliases.join("repo");
            std::os::unix::fs::symlink(&writable, &alias).expect("create gitdir alias");
            alias.join("gitdir")
        }
    };
    std::fs::write(
        workspace.join(".git"),
        format!("gitdir: {}\n", pointer_target.display()),
    )
    .expect("write Git pointer");
    let hook = gitdir.join("hooks/pre-commit");
    std::fs::write(&hook, "unchanged").expect("write Git hook");

    let script = r#"
set -eu
printf allowed > "$1/allowed.txt"
if (printf changed > "$1/gitdir/hooks/pre-commit") 2>/dev/null; then
    exit 10
fi
"#;
    let output = run_cmd_result_with_cwd_and_writable_roots(
        &[
            "/bin/sh",
            "-c",
            script,
            "resolved-gitdir-test",
            writable.to_str().expect("UTF-8 writable root"),
        ],
        &workspace,
        std::slice::from_ref(&writable),
        LONG_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
        /*network_access*/ true,
    )
    .await
    .expect("sandboxed command should complete");

    assert_eq!(
        (output.exit_code, output.stdout.text, output.stderr.text),
        (0, String::new(), String::new())
    );
    for (path, expected) in [
        (writable.join("allowed.txt"), "allowed"),
        (hook, "unchanged"),
    ] {
        assert_eq!(std::fs::read_to_string(path).expect("read file"), expected);
    }
}

#[tokio::test]
async fn reduced_workspace_preserves_metadata_write_protection() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let scratch = AbsolutePathBuf::try_from(temp.path())
        .expect("absolute path")
        .canonicalize()
        .expect("canonical scratch root");
    let retained = scratch.join("workspace");
    let dropped = retained.join("nested");
    let gitdir = retained.join("git-data");
    let codex = dropped.join(".codex");
    let agents = dropped.join(".agents");
    for directory in [&gitdir, &codex, &agents] {
        std::fs::create_dir_all(directory).expect("create metadata directory");
    }
    let git_pointer = format!("gitdir: {}\n", gitdir.display());
    let protected = [
        (dropped.join(".git"), git_pointer.as_str()),
        (gitdir.join("config"), "git config"),
        (codex.join("config.toml"), "codex config"),
        (agents.join("rules.md"), "agent rules"),
    ];
    for (path, contents) in &protected {
        std::fs::write(path, contents).expect("seed a protected file");
    }
    let workspace_profile = PermissionProfile::workspace_write_with(
        &[],
        NetworkSandboxPolicy::Enabled,
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );
    let original = workspace_profile
        .clone()
        .materialize_project_roots_with_workspace_roots(&[retained.clone(), dropped.clone()]);
    let authority = workspace_profile
        .materialize_project_roots_with_workspace_roots(std::slice::from_ref(&retained));
    let temporary_grant = AdditionalPermissionProfile {
        network: None,
        file_system: Some(FileSystemPermissions {
            entries: vec![FileSystemSandboxEntry::new(
                scratch.clone().into(),
                FileSystemAccessMode::Write,
            )],
            glob_scan_max_depth: None,
        }),
    };
    let mut profile = original;
    for (stage, grant_can_write) in [
        ("two workspaces", false),
        ("one workspace", false),
        ("temporary grant", true),
        ("expired grant", false),
        ("second intersection", false),
    ] {
        if matches!(stage, "one workspace" | "second intersection") {
            profile = intersect_effective_permission_profiles(&authority, &profile, &retained)
                .unwrap_or_else(|err| panic!("{stage}: {err}"));
        }
        let effective = if grant_can_write {
            effective_permission_profile(&profile, Some(&temporary_grant))
        } else {
            profile.clone()
        };
        let script = r#"
set -eu
printf allowed > "$1/allowed.txt"
printf allowed > "$2/allowed.txt"
if (printf allowed > "$3") 2>/dev/null; then
    printf 'scratch writable\n'
else
    printf 'scratch readonly\n'
fi
shift 3
for path do
    if (printf changed >> "$path") 2>/dev/null; then
        printf 'metadata writable: %s\n' "$path"
    fi
done
"#;
        let scratch_file = scratch.join("temporary.txt");
        let mut command = vec![
            "/bin/sh",
            "-c",
            script,
            "workspace-metadata-test",
            retained.to_str().expect("UTF-8 retained workspace"),
            dropped.to_str().expect("UTF-8 dropped workspace"),
            scratch_file.to_str().expect("UTF-8 scratch file"),
        ];
        command.extend(protected.iter().map(|(path, _)| path.to_str().unwrap()));
        let output = run_cmd_result_with_permission_profile_for_cwd(
            &command,
            retained.clone(),
            effective,
            create_env_from_core_vars(),
            LONG_TIMEOUT_MS,
            /*use_legacy_landlock*/ false,
        )
        .await
        .unwrap_or_else(|err| panic!("{stage}: {err:?}"));
        assert_eq!(
            (
                output.exit_code,
                output.stdout.text.as_str(),
                output.stderr.text.as_str()
            ),
            (
                0,
                if grant_can_write {
                    "scratch writable\n"
                } else {
                    "scratch readonly\n"
                },
                ""
            ),
            "{stage}"
        );
        for (path, expected) in &protected {
            assert_eq!(
                std::fs::read_to_string(path).expect("read metadata"),
                *expected,
                "{stage}: {path:?}"
            );
        }
        for workspace in [&retained, &dropped] {
            assert_eq!(
                std::fs::read_to_string(workspace.join("allowed.txt")).expect("read sibling"),
                "allowed",
                "{stage}: {workspace:?}"
            );
        }
    }
}
