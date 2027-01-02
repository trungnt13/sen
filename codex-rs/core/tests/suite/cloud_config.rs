use anyhow::Context;
use anyhow::Result;
use codex_config::CloudConfigBundleLoader;
use codex_config::LoaderOverrides;
use codex_config::loader::load_guardian_policy_snapshot;
use codex_config::test_support::CloudConfigBundleFixture;
use codex_exec_server::LOCAL_FS;
use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrorDetails;
use core_test_support::responses::start_mock_server;
use core_test_support::test_codex::test_codex;
use pretty_assertions::assert_eq;
use std::sync::Arc;
use std::sync::RwLock;
use tempfile::TempDir;

#[tokio::test]
async fn allow_local_false_rejects_session_startup() -> Result<()> {
    let server = start_mock_server().await;
    let error = test_codex()
        .with_cloud_config_bundle(
            CloudConfigBundleFixture::loader_with_enterprise_requirement("allow_local = false"),
        )
        .build_with_auto_env(&server)
        .await
        .err()
        .context("session started despite allow_local = false")?
        .downcast::<CodexErr>()?;
    let CodexErrorDetails::InvalidRequest(message) = error.details() else {
        panic!("expected InvalidRequest, got {error:?}");
    };
    assert_eq!(message, "Local sessions are not allowed on this device.");
    Ok(())
}

#[tokio::test]
async fn guardian_refresh_reports_live_thread_rejection() -> Result<()> {
    struct TestPolicyLoader {
        home: Arc<TempDir>,
        bundle: RwLock<CloudConfigBundleLoader>,
    }
    impl codex_core::GuardianPolicyLoader for TestPolicyLoader {
        fn load_guardian_policy_snapshot(
            &self,
            revision: u64,
        ) -> futures::future::BoxFuture<'_, std::io::Result<codex_config::GuardianPolicySnapshot>>
        {
            let bundle = self.bundle.read().unwrap().clone();
            Box::pin(async move {
                load_guardian_policy_snapshot(
                    LOCAL_FS.as_ref(),
                    self.home.path(),
                    &LoaderOverrides::without_managed_config_for_tests(),
                    &bundle,
                    revision,
                )
                .await
            })
        }
    }

    let server = start_mock_server().await;
    let home = Arc::new(TempDir::new()?);
    let loader = Arc::new(TestPolicyLoader {
        home: Arc::clone(&home),
        bundle: RwLock::new(
            CloudConfigBundleFixture::loader_with_enterprise_requirement(
                "guardian_policy_config = 'startup policy'",
            ),
        ),
    });
    let test = test_codex()
        .with_home(home)
        .with_thread_manager({
            let loader = Arc::clone(&loader);
            move |manager| manager.with_guardian_policy_loader(loader)
        })
        .build_with_auto_env(&server)
        .await?;
    let startup = test.codex.config().await;
    assert!(startup.guardian_policy_revision > 0);
    let policy = startup.guardian_policy_config.as_deref();
    assert_eq!(policy, Some("startup policy"));
    *loader.bundle.write().unwrap() =
        CloudConfigBundleFixture::loader_with_enterprise_config("auto_review = false");

    let error = test
        .thread_manager
        .refresh_guardian_policy()
        .await
        .expect_err("the live thread cannot apply the invalid Guardian fallback");
    assert_eq!(
        error.to_string(),
        "Guardian policy refresh rejected by one or more live threads"
    );
    Ok(())
}

#[tokio::test]
async fn refreshed_cloud_bundle_updates_later_sessions() -> Result<()> {
    let server = start_mock_server().await;
    let home = Arc::new(TempDir::new()?);
    let initial_bundle = CloudConfigBundleFixture::enterprise_requirement("")
        .add_enterprise_config(r#"developer_instructions = "initial managed instructions""#)
        .into_bundle();
    let latest = Arc::new(RwLock::new(initial_bundle));
    let getter_latest = Arc::clone(&latest);
    let loader = CloudConfigBundleLoader::from_getter(move || {
        let latest = Arc::clone(&getter_latest);
        async move { Ok(Some(latest.read().expect("bundle state lock").clone())) }
    });

    let mut initial_builder = test_codex()
        .with_home(Arc::clone(&home))
        .with_cloud_config_bundle(loader.clone());
    let initial = initial_builder.build_with_auto_env(&server).await?;
    assert_eq!(
        initial
            .codex
            .config()
            .await
            .developer_instructions
            .as_deref(),
        Some("initial managed instructions")
    );

    *latest.write().expect("bundle state lock") =
        CloudConfigBundleFixture::enterprise_requirement("")
            .add_enterprise_config(r#"developer_instructions = "refreshed managed instructions""#)
            .into_bundle();

    let mut refreshed_builder = test_codex()
        .with_home(home)
        .with_cloud_config_bundle(loader);
    let refreshed = refreshed_builder.build_with_auto_env(&server).await?;
    assert_eq!(
        refreshed
            .codex
            .config()
            .await
            .developer_instructions
            .as_deref(),
        Some("refreshed managed instructions")
    );

    Ok(())
}
