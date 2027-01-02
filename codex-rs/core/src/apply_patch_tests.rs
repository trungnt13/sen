use super::*;
use codex_utils_path_uri::PathConvention;
use codex_utils_path_uri::PathUri;
use codex_utils_path_uri::RegisteredPath;
use pretty_assertions::assert_eq;

use tempfile::tempdir;

#[test]
fn convert_apply_patch_maps_add_variant() {
    let tmp = tempdir().expect("tmp");
    let path = tmp.path().join("a.txt");
    let path_uri = PathUri::from_host_native_path(&path).expect("absolute test path");
    let action = ApplyPatchAction::new_add_for_test(&path_uri, "hello".to_string());

    let got = convert_apply_patch_to_protocol(&action).expect("representable path");

    assert_eq!(
        got.get(path.to_str().unwrap()),
        Some(&FileChange::Add {
            content: "hello".to_string()
        })
    );
}

#[test]
fn approval_requires_an_exact_native_name() {
    let cwd = RegisteredPath::new("Build".into(), PathUri::parse("file:///work/%FE/").unwrap());
    assert!(cwd.resolve_uri("README.md").is_none());
    let cwd = cwd.path;
    let readme = cwd.join("README.md").unwrap();
    let child = cwd.join("sub").unwrap();
    assert_eq!(approval_path(&readme, &child).unwrap(), "../README.md");
    assert_eq!(approval_path(&readme, &cwd).unwrap(), "README.md");
    assert!(approval_path(&PathUri::parse("file:///work/%FE/%FF").unwrap(), &cwd).is_err());
    let opaque = LegacyAppPathString::from_string("/C:/a")
        .to_path_uri(PathConvention::Posix)
        .unwrap();
    assert_eq!(approval_path(&opaque, &cwd).unwrap(), "/C:/a");
    assert!(approval_path(&PathUri::parse("file:///tmp/%FE").unwrap(), &cwd).is_err());
    let backslash = PathUri::parse("file:///repo/a%5Cb").unwrap();
    assert_eq!(approval_path(&backslash, &cwd).unwrap(), r"/repo/a\b");
}

#[tokio::test]
async fn approval_never_silently_drops_a_patch_entry() {
    // These POSIX files compare equal as PathBuf keys on Windows.
    let args = codex_apply_patch::parse_patch(
        "*** Begin Patch\n*** Add File: a/b\n+first\n*** Add File: a\\b\n+second\n*** End Patch",
    )
    .unwrap();
    let cwd = PathUri::parse("file:///repo").unwrap();
    let action = codex_apply_patch::verify_apply_patch_args(
        args,
        &cwd,
        codex_exec_server::LOCAL_FS.as_ref(),
        /*sandbox*/ None,
    )
    .await
    .unwrap();
    let changes = convert_apply_patch_to_protocol(&action).unwrap();
    assert!(changes.contains_key("/repo/a/b"));
    assert!(changes.contains_key(r"/repo/a\b"));
}
