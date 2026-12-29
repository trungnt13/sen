use anyhow::Result;
use codex_protocol::models::PermissionProfile;
use codex_protocol::sandbox::SandboxType;
use core_test_support::responses::ev_completed;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::test_codex::test_codex;
use pretty_assertions::assert_eq;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_local_thread_uses_no_windows_sandbox() -> Result<()> {
    let server = start_mock_server().await;
    mount_sse_once(&server, sse(vec![ev_completed("done")])).await;
    let test = test_codex()
        .with_config(|config| {
            config.prefer_mxc = false;
            config.permissions.windows_sandbox_type = SandboxType::None;
            config
                .permissions
                .set_permission_profile(PermissionProfile::read_only())
                .expect("set test permissions");
        })
        // This explicitly exercises host-local selection, including on remote-executor CI.
        .build(&server)
        .await?;
    test.submit_text_turn("Inspect the sandbox.").await?;
    assert_eq!(
        codex_core::test_support::environment_windows_sandbox_types(&test.codex).await,
        vec![("local".to_string(), SandboxType::None)]
    );
    Ok(())
}
