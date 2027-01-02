use std::path::Path;

use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::PermissionIntersectionError;
use super::intersect_effective_permission_profiles;
use crate::models::PermissionProfile;
use crate::permissions::FileSystemAccessMode;
use crate::permissions::FileSystemAccessMode::Deny;
use crate::permissions::FileSystemAccessMode::Read;
use crate::permissions::FileSystemAccessMode::Write;
use crate::permissions::FileSystemPath;
use crate::permissions::FileSystemPolicyProjection;
use crate::permissions::FileSystemSandboxEntry;
use crate::permissions::FileSystemSandboxPolicy;
use crate::permissions::FileSystemSandboxPolicyContext;
use crate::permissions::FileSystemSpecialPath;
use crate::permissions::FileSystemSpecialPath::Minimal;
use crate::permissions::FileSystemSpecialPath::Tmpdir;
use crate::permissions::NetworkSandboxPolicy;
use crate::permissions::NetworkSandboxPolicy::Enabled;
use crate::permissions::NetworkSandboxPolicy::Restricted;
use crate::permissions::ReadDenyMatcher;
use crate::permissions::project_roots_glob_pattern;

fn absolute(path: &Path) -> AbsolutePathBuf {
    AbsolutePathBuf::from_absolute_path(path).expect("absolute test path")
}

fn canonical(temp: &TempDir) -> AbsolutePathBuf {
    absolute(temp.path())
        .canonicalize()
        .expect("canonical root")
}

fn managed(entries: Vec<FileSystemSandboxEntry>) -> PermissionProfile {
    PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::restricted(entries),
        Restricted,
    )
}

fn entry(path: &Path, access: FileSystemAccessMode) -> FileSystemSandboxEntry {
    FileSystemSandboxEntry::new(absolute(path).into(), access)
}

fn special(value: FileSystemSpecialPath, access: FileSystemAccessMode) -> FileSystemSandboxEntry {
    FileSystemSandboxEntry::new(FileSystemPath::Special { value }, access)
}

fn skipped(path: FileSystemPath, access: FileSystemAccessMode) -> FileSystemSandboxEntry {
    FileSystemSandboxEntry::skip_missing_path(path, access)
}

fn deny_glob(pattern: &str) -> FileSystemSandboxEntry {
    FileSystemSandboxEntry::new(
        FileSystemPath::GlobPattern {
            pattern: pattern.into(),
        },
        Deny,
    )
}

fn root_read() -> FileSystemSandboxEntry {
    FileSystemSandboxPolicy::read_only().entries[0].clone()
}

fn rooted(
    root: &AbsolutePathBuf,
    access: FileSystemAccessMode,
    entries: impl IntoIterator<Item = FileSystemSandboxEntry>,
) -> PermissionProfile {
    let mut all_entries = vec![root_read(), entry(root.as_path(), access)];
    all_entries.extend(entries);
    managed(all_entries)
}

fn workspace(root: &AbsolutePathBuf, network: NetworkSandboxPolicy) -> PermissionProfile {
    PermissionProfile::workspace_write_with(
        &[],
        network,
        /*exclude_tmpdir_env_var*/ false,
        /*exclude_slash_tmp*/ true,
    )
    .materialize_project_roots_with_workspace_roots(std::slice::from_ref(root))
}

fn intersection(
    left: &PermissionProfile,
    right: &PermissionProfile,
    cwd: &AbsolutePathBuf,
) -> PermissionProfile {
    intersect_effective_permission_profiles(left, right, cwd.as_path()).expect("safe intersection")
}

#[test]
fn effective_workspace_intersection_preserves_network_metadata_and_temp() {
    let temp = TempDir::new().expect("workspace");
    let root = canonical(&temp);
    let project = root.join("project");
    std::fs::create_dir(project.as_path()).expect("project directory");
    let gitdir = root.join("external-gitdir");
    std::fs::create_dir(gitdir.as_path()).expect("worktree gitdir");
    std::fs::write(
        project.join(".git").as_path(),
        format!("gitdir: {}", gitdir.as_path().display()),
    )
    .expect("worktree git pointer");
    let authority = workspace(&root, Enabled);
    let mut requested_policy = workspace(&project, Restricted).file_system_sandbox_policy();
    requested_policy
        .entries
        .push(skipped(gitdir.clone().into(), Read));
    let requested = PermissionProfile::from_runtime_permissions(&requested_policy, Restricted);
    let result = intersection(&authority, &requested, &project);
    let policy = result.file_system_sandbox_policy();

    // Keep :tmpdir independent of the workspace fixtures, which themselves live
    // under the host's temporary directory.
    let scratch = TempDir::new().expect("temporary directory grant");
    let scratch_root = canonical(&scratch);
    let cwd = PathUri::from_abs_path(&root);
    let temporary_directories = [PathUri::from_abs_path(&scratch_root)];
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd,
        workspace_roots: std::slice::from_ref(&cwd),
        user_home_dir: None,
        temporary_directories: Some(&temporary_directories),
    };
    assert_eq!(
        [&root, &project, &scratch_root]
            .map(|path| policy.resolve_access(&PathUri::from_abs_path(path), &context)),
        [Read, Write, Write]
    );
    assert_eq!(result.network_sandbox_policy(), Restricted);
    assert!(policy.entries.contains(&special(Tmpdir, Write)));
    for name in [".git", ".agents", ".codex", ".aws"] {
        let protected = project.join(name);
        assert!(!policy.can_write_local_path_with_cwd(protected.as_path(), root.as_path()));
        assert!(policy.entries.contains(&skipped(protected.into(), Read)));
    }
    assert!(policy.entries.contains(&skipped(gitdir.into(), Read)));
    let strict = rooted(
        &project,
        Write,
        [entry(project.join(".git").as_path(), Read)],
    );
    let strict = intersection(&requested, &strict, &project).file_system_sandbox_policy();
    let git_protection = entry(project.join(".git").as_path(), Read);
    assert!(strict.entries.contains(&git_protection));
}

#[test]
fn exact_denies_nested_read_carveouts_and_reopened_writes_are_preserved() {
    let temp = TempDir::new().expect("workspace");
    let root = canonical(&temp);
    let shared = root.join("shared");
    let editable = shared.join("editable");
    let left_secret = root.join("left-secret.env");
    let right_secret = root.join("right-secret.token");
    for directory in [&editable, &left_secret, &right_secret] {
        std::fs::create_dir_all(directory.as_path()).expect("policy directory");
    }
    let left = rooted(
        &root,
        Write,
        [
            entry(shared.as_path(), Read),
            entry(editable.as_path(), Write),
            entry(left_secret.as_path(), Deny),
            deny_glob("**/*.env"),
        ],
    );
    let mut left_policy = left.file_system_sandbox_policy();
    left_policy.glob_scan_max_depth = Some(2);
    let left = PermissionProfile::from_runtime_permissions(&left_policy, Restricted);
    let right = rooted(
        &root,
        Write,
        [
            entry(shared.as_path(), Write),
            entry(editable.as_path(), Write),
            entry(right_secret.as_path(), Deny),
            deny_glob("**/*.token"),
        ],
    );
    let mut right_policy = right.file_system_sandbox_policy();
    right_policy.glob_scan_max_depth = Some(4);
    let right = PermissionProfile::from_runtime_permissions(&right_policy, Restricted);
    let result = intersection(&left, &right, &root);
    let policy = result.file_system_sandbox_policy();
    let denies = ReadDenyMatcher::try_new_for_local_paths(&policy, root.as_path())
        .expect("valid merged deny globs")
        .expect("merged denies");
    assert_eq!(
        [&root, &shared, &editable]
            .map(|path| policy
                .resolve_access_for_local_path_with_cwd(path.as_path(), root.as_path())),
        [Write, Read, Write]
    );
    assert_eq!(
        [
            &left_secret,
            &right_secret,
            &root.join("credentials.env"),
            &root.join("credentials.token"),
        ]
        .map(|path| denies.is_local_path_read_denied(path.as_path())),
        [true, true, true, true]
    );
    assert_eq!(policy.glob_scan_max_depth, Some(4));
    assert!(policy.entries.contains(&entry(left_secret.as_path(), Deny)));
    assert_eq!(result, intersection(&right, &left, &root));
    let unbounded = rooted(&root, Write, [deny_glob("**/*.key")]);
    assert_eq!(
        intersection(&left, &unbounded, &root)
            .file_system_sandbox_policy()
            .glob_scan_max_depth,
        None
    );
}

#[test]
fn temporary_directory_restrictions_fail_closed() {
    let temp = TempDir::new().expect("workspace");
    let root = canonical(&temp);
    let writable = workspace(&root, Restricted);
    for access in [Read, Deny] {
        let restricted = rooted(&root, Write, [special(Tmpdir, access)]);
        assert!(matches!(
            intersect_effective_permission_profiles(&restricted, &writable, root.as_path()),
            Err(PermissionIntersectionError::UnsupportedPath(_))
        ));
    }
}

#[test]
fn identical_unrestricted_and_disabled_profiles_keep_existing_enforcement() {
    let temp = TempDir::new().expect("workspace");
    let root = absolute(temp.path());
    let readonly = PermissionProfile::read_only();
    let disabled = PermissionProfile::Disabled;
    assert_eq!(intersection(&disabled, &readonly, &root), readonly);
    assert_eq!(intersection(&readonly, &disabled, &root), readonly);
    assert_eq!(intersection(&disabled, &disabled, &root), disabled);
    let unrestricted = PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::unrestricted(),
        Enabled,
    );
    assert_eq!(intersection(&unrestricted, &readonly, &root), readonly);

    let minimal = managed(vec![special(Minimal, Read)]);
    assert_eq!(intersection(&minimal, &minimal, &root), minimal);
    let filesystem_root = root.as_path().ancestors().last().unwrap();
    let explicit = managed(vec![entry(filesystem_root, Read)]);
    assert!(
        !intersection(&explicit, &explicit, &root)
            .file_system_sandbox_policy()
            .has_full_disk_read_access()
    );
}

#[test]
fn unsupported_unresolved_and_optional_policy_shapes_fail_closed() {
    let temp = TempDir::new().expect("workspace");
    let root = canonical(&temp);
    let readonly = PermissionProfile::read_only();
    let external = PermissionProfile::External { network: Enabled };
    for (left, right) in [(&external, &readonly), (&readonly, &external)] {
        assert_eq!(
            intersect_effective_permission_profiles(left, right, root.as_path()),
            Err(PermissionIntersectionError::ExternalSandbox)
        );
    }
    let unmaterialized = PermissionProfile::workspace_write();
    assert!(matches!(
        intersect_effective_permission_profiles(&unmaterialized, &readonly, root.as_path()),
        Err(PermissionIntersectionError::UnsupportedPath(_))
    ));
    let minimal = managed(vec![special(Minimal, Read)]);
    assert_eq!(
        intersect_effective_permission_profiles(&minimal, &readonly, root.as_path()),
        Err(PermissionIntersectionError::PlatformDefaults)
    );

    let optional_write = rooted(&root, Write, [skipped(root.clone().into(), Write)]);
    let invalid_glob = rooted(&root, Write, [deny_glob("**/[z-a]")]);
    let optional_glob = rooted(&root, Write, [skipped(deny_glob("**/*.env").path, Deny)]);
    let unresolved_pattern = project_roots_glob_pattern(Path::new("**/*.env"));
    let unresolved_glob = rooted(&root, Write, [deny_glob(&unresolved_pattern)]);
    let duplicate_tmpdir = managed(vec![
        root_read(),
        special(Tmpdir, Read),
        skipped(FileSystemPath::Special { value: Tmpdir }, Write),
    ]);
    for unsupported in [
        &optional_write,
        &invalid_glob,
        &optional_glob,
        &unresolved_glob,
        &duplicate_tmpdir,
    ] {
        assert!(matches!(
            intersect_effective_permission_profiles(unsupported, &readonly, root.as_path()),
            Err(PermissionIntersectionError::UnsupportedPath(_))
        ));
    }
    assert!(matches!(
        intersect_effective_permission_profiles(
            &readonly,
            &readonly,
            Path::new("relative/workspace")
        ),
        Err(PermissionIntersectionError::UnsupportedPath(_))
    ));
}

#[cfg(unix)]
#[test]
fn canonical_grants_cannot_escape_through_readable_or_writable_symlinks() {
    let temp = TempDir::new().expect("workspace");
    let root = canonical(&temp);
    let outside_temp = TempDir::new().expect("outside workspace");
    let outside = canonical(&outside_temp);
    let escaped = root.join("escaped");
    let inside = root.join("inside");
    let internal_alias = root.join("internal-alias");
    std::fs::create_dir(inside.as_path()).expect("inside directory");
    std::os::unix::fs::symlink(outside.as_path(), escaped.as_path()).expect("outside symlink");
    std::os::unix::fs::symlink(inside.as_path(), internal_alias.as_path()).expect("inside symlink");

    let parent = rooted(&root, Write, []);
    let child = rooted(&escaped, Write, []);
    let policy = intersection(&parent, &child, &root).file_system_sandbox_policy();
    assert!(!policy.can_write_local_path_with_cwd(outside.as_path(), root.as_path()));

    let parent = managed(vec![entry(root.as_path(), Read)]);
    let child = managed(vec![entry(escaped.as_path(), Read)]);
    assert!(matches!(
        intersect_effective_permission_profiles(&parent, &child, root.as_path()),
        Err(PermissionIntersectionError::UnsupportedPath(_))
    ));

    let parent = rooted(&root, Write, []);
    let child = rooted(&internal_alias, Write, []);
    let policy = intersection(&parent, &child, &root).file_system_sandbox_policy();
    assert!(policy.can_write_local_path_with_cwd(inside.as_path(), root.as_path()));
    assert!(
        !policy
            .entries
            .contains(&entry(internal_alias.as_path(), Write))
    );
}

/// A writable workspace containing a nested repository whose .git file names another directory.
struct LinkedRepository {
    _temp: TempDir,
    root: AbsolutePathBuf,
    nested: AbsolutePathBuf,
}

impl LinkedRepository {
    fn new(gitdir: &str) -> Self {
        let temp = TempDir::new().expect("workspace");
        let root = canonical(&temp);
        let nested = root.join("nested");
        for name in [".agents", ".aws", ".codex", "git-data/hooks"] {
            std::fs::create_dir_all(nested.join(name).as_path()).expect("nested directory");
        }
        std::fs::create_dir_all(root.join("git-data/hooks").as_path()).expect("git directory");
        std::fs::write(nested.join(".git").as_path(), format!("gitdir: {gitdir}"))
            .expect("git pointer");
        Self {
            _temp: temp,
            root,
            nested,
        }
    }

    fn grant(&self, writable: &[&str]) -> PermissionProfile {
        let entries = writable
            .iter()
            .map(|path| entry(self.root.join(path).as_path(), Write));
        rooted(&self.root, Write, entries)
    }

    /// Returns the writable paths, checking that argument order does not matter.
    fn writable<'a>(
        &self,
        left: &PermissionProfile,
        right: &PermissionProfile,
        paths: &[&'a str],
    ) -> Vec<&'a str> {
        let [forward, backward] = [(left, right), (right, left)].map(|(left, right)| {
            let policy = intersection(left, right, &self.root).file_system_sandbox_policy();
            paths
                .iter()
                .copied()
                .filter(|path| {
                    let path = self.root.join(path);
                    policy.can_write_local_path_with_cwd(path.as_path(), self.root.as_path())
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(forward, backward);
        forward
    }
}

#[test]
fn linked_gitdir_stays_read_only_unless_both_profiles_grant_it() {
    let paths = [
        "sibling",
        "nested/sibling",
        "git-data/config",
        "git-data/hooks/pre-commit",
    ];
    let siblings = &paths[..2];
    let repository = LinkedRepository::new("../git-data");
    let reduced = repository.grant(&[]);
    let protected = repository.grant(&["nested"]);
    assert_eq!(repository.writable(&reduced, &protected, &paths), siblings);
    let once = intersection(&reduced, &protected, &repository.root);
    assert_eq!(repository.writable(&reduced, &once, &paths), siblings);

    // One profile cannot reopen what the other protects, even below the git directory.
    for grant in ["git-data", "git-data/hooks"] {
        let granted = repository.grant(&[grant]);
        assert_eq!(repository.writable(&granted, &protected, &paths), siblings);
    }
    let granted = repository.grant(&["nested", "git-data"]);
    assert_eq!(repository.writable(&reduced, &granted, &paths), paths);
    let hooks = repository.grant(&["nested", "git-data/hooks"]);
    assert_eq!(
        repository.writable(&granted, &hooks, &paths),
        [siblings, &["git-data/hooks/pre-commit"]].concat()
    );

    // A pointer that names no git directory protects nothing beyond itself.
    for pointer in ["not a pointer", "gitdir: ../missing"] {
        std::fs::write(repository.nested.join(".git").as_path(), pointer).expect("git pointer");
        assert_eq!(repository.writable(&reduced, &protected, &paths), paths);
    }
}

#[test]
fn linked_gitdir_inside_a_dropped_root_stays_read_only() {
    let repository = LinkedRepository::new("git-data");
    let paths = ["nested/sibling", "nested/git-data/config"];
    assert_eq!(
        repository.writable(
            &repository.grant(&[]),
            &repository.grant(&["nested"]),
            &paths
        ),
        ["nested/sibling"]
    );
}

#[cfg(unix)]
#[test]
fn symlinked_gitdir_protects_its_physical_target() {
    let outside = TempDir::new().expect("outside directory");
    for inside in [true, false] {
        let repository = LinkedRepository::new("../git-data");
        let link = if inside {
            repository.root.join("link-git")
        } else {
            canonical(&outside).join("link-git")
        };
        std::os::unix::fs::symlink(repository.root.join("git-data").as_path(), link.as_path())
            .expect("link git directory");
        std::fs::write(
            repository.nested.join(".git").as_path(),
            format!("gitdir: {}", link.as_path().display()),
        )
        .expect("git pointer");
        let paths = ["sibling", "git-data/config"];
        let reduced = repository.grant(&[]);
        let protected = repository.grant(&["nested"]);
        assert_eq!(
            repository.writable(&reduced, &protected, &paths),
            ["sibling"]
        );
        let once = intersection(&reduced, &protected, &repository.root);
        assert_eq!(repository.writable(&reduced, &once, &paths), ["sibling"]);
        let granted = repository.grant(&["nested", "git-data"]);
        assert_eq!(repository.writable(&granted, &granted, &paths), paths);
        assert_eq!(repository.writable(&reduced, &granted, &paths), paths);
    }
}

#[test]
fn reduced_profile_survives_a_removed_gitdir_without_trusting_its_helpers() {
    let repository = LinkedRepository::new("../git-data");
    let gitdir = repository.root.join("git-data");
    let reduced = repository.grant(&[]);
    let once = intersection(&reduced, &repository.grant(&["nested"]), &repository.root);
    // Only launch-time write masks may depend on a path the repository chose.
    let trusted = once
        .file_system_sandbox_policy()
        .resolve_for_enforcement(
            repository.root.as_path(),
            FileSystemPolicyProjection::PreSandboxExecutable,
        )
        .expect("resolve helper permissions");
    assert!(
        trusted
            .writable_roots
            .iter()
            .any(|root| root.is_path_writable(gitdir.as_path()))
    );

    std::fs::remove_dir_all(gitdir.as_path()).expect("remove git directory");
    assert_eq!(
        repository.writable(&reduced, &once, &["sibling"]),
        ["sibling"]
    );
}

#[test]
fn unneeded_gitdir_restrictions_are_not_saved() {
    let repository = LinkedRepository::new("../git-data");
    std::fs::create_dir(repository.root.join("retained").as_path()).expect("retained directory");
    let gitdir = repository.root.join("git-data");
    let protected = repository.grant(&["nested"]);
    for authority in [
        PermissionProfile::read_only(),
        rooted(&repository.root.join("retained"), Write, []),
    ] {
        let once = intersection(&authority, &protected, &repository.root);
        assert!(
            !once
                .file_system_sandbox_policy()
                .entries
                .iter()
                .any(|entry| entry.path == gitdir.clone().into())
        );
        assert_eq!(intersection(&authority, &once, &repository.root), once);
    }

    // A path the repository chose must not turn a glob denial into an exact one.
    let pattern = format!("{}/git-*", repository.root.as_path().display());
    let denied = rooted(
        &repository.root,
        Write,
        [
            entry(repository.nested.as_path(), Write),
            deny_glob(&pattern),
        ],
    );
    let policy = intersection(&repository.grant(&[]), &denied, &repository.root)
        .file_system_sandbox_policy();
    assert_eq!(
        policy
            .entries
            .iter()
            .filter(|entry| entry.access == Deny)
            .collect::<Vec<_>>(),
        [&deny_glob(&pattern)]
    );
    // Commands can bind a home-relative glob elsewhere, so the mask must not depend on it.
    assert!(policy.entries.contains(&skipped(gitdir.into(), Read)));
}

/// Resolves access once a command binds :tmpdir, which can differ from this process.
fn access_with_tmpdir(
    profile: &PermissionProfile,
    path: &AbsolutePathBuf,
    cwd: &AbsolutePathBuf,
    tmpdir: Option<&AbsolutePathBuf>,
) -> FileSystemAccessMode {
    let cwd = PathUri::from_abs_path(cwd);
    let temporary_directories: Vec<_> = tmpdir.map(PathUri::from_abs_path).into_iter().collect();
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd,
        workspace_roots: std::slice::from_ref(&cwd),
        user_home_dir: None,
        temporary_directories: Some(&temporary_directories),
    };
    profile
        .file_system_sandbox_policy()
        .resolve_access(&PathUri::from_abs_path(path), &context)
}

#[test]
fn gitdir_stays_protected_wherever_a_command_binds_tmpdir() {
    let repository = LinkedRepository::new("../git-data");
    let root = &repository.root;
    // Outside the workspace, so only :tmpdir can make it writable.
    let outside = TempDir::new().expect("outside directory");
    let denied_parent = canonical(&outside);
    let outside = denied_parent.join("scratch");
    let gitdir = outside.join("git-data");
    std::fs::create_dir_all(gitdir.as_path()).expect("git directory");
    std::fs::write(
        repository.nested.join(".git").as_path(),
        format!("gitdir: {}", gitdir.as_path().display()),
    )
    .expect("git pointer");
    let profile = |read_root: bool, writable: &[&str], extra: &[FileSystemSandboxEntry]| {
        let mut entries = vec![entry(root.as_path(), Write), special(Tmpdir, Write)];
        entries.extend(read_root.then(root_read));
        entries.extend(
            writable
                .iter()
                .map(|path| entry(root.join(path).as_path(), Write)),
        );
        entries.extend(extra.iter().cloned());
        managed(entries)
    };
    let reduced = profile(true, &[], &[]);
    let saved_mask = skipped(gitdir.clone().into(), Read);
    let exact_deny = entry(gitdir.as_path(), Deny);
    for (authority, requested, expected) in [
        (&reduced, profile(true, &["nested"], &[]), Read),
        (&reduced, profile(true, &["nested"], &[saved_mask]), Read),
        (
            &profile(true, &[], &[exact_deny]),
            profile(true, &["nested"], &[]),
            Deny,
        ),
    ] {
        let once = intersection(authority, &requested, root);
        let twice = intersection(authority, &once, root);
        for profile in [once, twice] {
            assert_eq!(
                [None, Some(&outside)]
                    .map(|tmpdir| access_with_tmpdir(&profile, &gitdir, root, tmpdir)),
                [expected, expected]
            );
            // The temporary directory itself stays usable.
            assert_eq!(
                access_with_tmpdir(&profile, &outside.join("file"), root, Some(&outside)),
                Write
            );
        }
    }

    // A mask would add read access that one profile lacks, so the shared grant is withheld.
    for (authority_reads, requested_reads) in [(false, false), (false, true), (true, false)] {
        let unreadable = intersection(
            &profile(authority_reads, &[], &[]),
            &profile(requested_reads, &["nested"], &[]),
            root,
        );
        assert_eq!(
            access_with_tmpdir(&unreadable, &gitdir, root, Some(&outside)),
            Deny
        );
    }

    // An existing denial already protects the directory, so the grant can stay.
    let denied = intersection(
        &profile(false, &[], &[entry(gitdir.as_path(), Deny)]),
        &profile(false, &["nested"], &[]),
        root,
    );
    assert_eq!(
        [&gitdir, &outside.join("file")].map(|path| access_with_tmpdir(
            &denied,
            path,
            root,
            Some(&outside)
        )),
        [Deny, Write]
    );

    // A broader denial does not hold once :tmpdir is bound below it.
    let pattern = format!("{}/**", denied_parent.as_path().display());
    for broad in [entry(denied_parent.as_path(), Deny), deny_glob(&pattern)] {
        let reduced = intersection(
            &profile(true, &[], std::slice::from_ref(&broad)),
            &profile(true, &["nested"], &[broad]),
            root,
        );
        assert_ne!(
            access_with_tmpdir(&reduced, &gitdir.join("config"), root, Some(&outside)),
            Write
        );
    }

    // A repository that stays a writable root keeps protecting its git directory.
    let repository_only = |extra: &[FileSystemSandboxEntry]| {
        let entries = [
            entry(repository.nested.as_path(), Write),
            special(Tmpdir, Write),
        ];
        managed([&entries, extra].concat())
    };
    let extra = entry(root.join("git-data").as_path(), Write);
    let retained = intersection(
        &repository_only(&[]),
        &repository_only(&[extra]),
        &repository.nested,
    );
    assert!(
        retained
            .file_system_sandbox_policy()
            .entries
            .contains(&special(Tmpdir, Write))
    );

    let extra = entry(root.join("git-data").as_path(), Write);
    let retained = intersection(
        &profile(false, &["nested"], &[]),
        &profile(false, &["nested"], &[extra]),
        root,
    );
    assert_eq!(
        [&gitdir.join("config"), &outside.join("file")].map(|path| {
            let policy = retained.file_system_sandbox_policy();
            let root_protects = policy
                .get_writable_roots_with_cwd(root.as_path())
                .iter()
                .any(|root| {
                    root.read_only_subpaths
                        .iter()
                        .any(|protected| path.as_path().starts_with(protected.as_path()))
                });
            let access = access_with_tmpdir(&retained, path, root, Some(&outside));
            access == Write && !root_protects
        }),
        [false, true]
    );

    // A grant that only one profile has must not become a lasting read.
    let read = entry(gitdir.as_path(), Read);
    let mut worker = profile(false, &["nested"], &[read]).file_system_sandbox_policy();
    worker
        .entries
        .retain(|entry| entry.path != special(Tmpdir, Write).path);
    let worker = PermissionProfile::from_runtime_permissions(&worker, Restricted);
    let kept = intersection(&profile(false, &["nested"], &[]), &worker, root);
    assert_eq!(access_with_tmpdir(&kept, &gitdir, root, None), Deny);
}

#[cfg(unix)]
#[test]
fn read_only_gitdir_behind_a_symlink_does_not_block_later_intersections() {
    let repository = LinkedRepository::new("../link-git");
    let outside = TempDir::new().expect("outside directory");
    let link = repository.root.join("link-git");
    std::os::unix::fs::symlink(canonical(&outside).as_path(), link.as_path()).expect("link");
    let reduced = repository.grant(&[]);
    let once = intersect_effective_permission_profiles(
        &reduced,
        &repository.grant(&["nested"]),
        repository.root.as_path(),
    );
    let twice = once.clone().and_then(|once| {
        intersect_effective_permission_profiles(&reduced, &once, repository.root.as_path())
    });
    assert_eq!([once.is_ok(), twice.is_ok()], [true, true]);
}

#[test]
fn optional_read_shared_by_both_profiles_is_kept() {
    let temp = TempDir::new().expect("workspace");
    let root = canonical(&temp);
    for directory in ["left", "right", "git-data"] {
        std::fs::create_dir(root.join(directory).as_path()).expect("create directory");
    }
    let gitdir = root.join("git-data");
    let profile = |name: &str| {
        let directory = root.join(name);
        std::fs::write(directory.join(".git").as_path(), "gitdir: ../git-data")
            .expect("git pointer");
        managed(vec![
            entry(directory.as_path(), Write),
            skipped(gitdir.clone().into(), Read),
        ])
    };
    let policy =
        intersection(&profile("left"), &profile("right"), &root).file_system_sandbox_policy();
    assert!(policy.can_read_local_path_with_cwd(gitdir.as_path(), root.as_path()));
}

#[test]
fn linked_gitdir_never_grants_read_access() {
    let repository = LinkedRepository::new("../git-data");
    let outside = TempDir::new().expect("outside directory");
    let outside = canonical(&outside);
    std::fs::write(
        repository.nested.join(".git").as_path(),
        format!("gitdir: {}", outside.as_path().display()),
    )
    .expect("git pointer");
    let profile = |extra| {
        managed(
            [
                vec![
                    entry(repository.root.as_path(), Write),
                    entry(repository.nested.as_path(), Write),
                ],
                extra,
            ]
            .concat(),
        )
    };
    let extra = vec![entry(repository.root.join("git-data").as_path(), Read)];
    let policy = intersection(&profile(Vec::new()), &profile(extra), &repository.root)
        .file_system_sandbox_policy();
    assert!(!policy.can_read_local_path_with_cwd(outside.as_path(), repository.root.as_path()));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_system_path_aliases_share_the_same_physical_permissions() {
    let temp = TempDir::new_in("/tmp").expect("workspace under system path alias");
    let canonical = canonical(&temp);
    let alias = absolute(
        &Path::new("/").join(
            canonical
                .as_path()
                .strip_prefix("/private")
                .expect("macOS alias"),
        ),
    );
    for access in [Read, Write] {
        let left = managed(vec![entry(alias.as_path(), access)]);
        let right = managed(vec![entry(canonical.as_path(), access)]);
        let policy = intersection(&left, &right, &canonical).file_system_sandbox_policy();
        assert_eq!(
            policy.resolve_access_for_local_path_with_cwd(canonical.as_path(), canonical.as_path()),
            access
        );
    }
    let policy = intersection(
        &workspace(&alias, Enabled),
        &workspace(&canonical, Restricted),
        &canonical,
    )
    .file_system_sandbox_policy();
    assert!(policy.can_write_local_path_with_cwd(canonical.as_path(), canonical.as_path()));
}
