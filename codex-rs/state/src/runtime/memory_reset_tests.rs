use super::StateRuntime;
use crate::SqliteConfig;
use crate::Stage1JobClaimOutcome;
use crate::runtime::test_support::test_thread_metadata;
use codex_protocol::ThreadId;
use codex_utils_absolute_path::test_support::PathExt;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn memory_store_reopens_and_resets_without_losing_threads() -> anyhow::Result<()> {
    let home = crate::runtime::test_support::unique_temp_dir();
    let sqlite = SqliteConfig::new_for_testing(home.as_path().abs());
    let db = StateRuntime::init(sqlite.clone(), "test-provider".to_string()).await?;
    assert!(!sqlite.memories_db_path().exists());
    let thread_id = ThreadId::new();
    let metadata = test_thread_metadata(home.as_path(), thread_id, home.as_path().join("project"));
    db.upsert_thread(&metadata).await?;

    let store = db.memories();
    let Stage1JobClaimOutcome::Claimed { ownership_token } = store
        .try_claim_stage1_job(
            thread_id,
            thread_id,
            metadata.updated_at.timestamp(),
            /*lease_seconds*/ 60,
            /*max_running_jobs*/ 1,
        )
        .await?
    else {
        panic!("the memory store must claim a new source")
    };
    assert!(
        store
            .mark_stage1_job_succeeded(
                thread_id,
                &ownership_token,
                metadata.updated_at.timestamp(),
                "summary",
                /*rollout_slug*/ None,
            )
            .await?
    );
    db.close().await;

    let db = StateRuntime::init(sqlite.clone(), "test-provider".to_string()).await?;
    let store = db.memories();
    let outputs = store.list_stage1_outputs_for_global(/*n*/ 10).await?;
    assert_eq!(
        outputs
            .iter()
            .map(|output| output.rollout_summary.as_str())
            .collect::<Vec<_>>(),
        vec!["summary"],
    );
    db.delete_thread(thread_id).await?;
    assert!(
        store
            .list_stage1_outputs_for_global(/*n*/ 10)
            .await?
            .is_empty()
    );

    db.upsert_thread(&metadata).await?;
    let Stage1JobClaimOutcome::Claimed { ownership_token } = store
        .try_claim_stage1_job(
            thread_id,
            thread_id,
            metadata.updated_at.timestamp(),
            /*lease_seconds*/ 60,
            /*max_running_jobs*/ 1,
        )
        .await?
    else {
        panic!("deletion must clear the job watermark")
    };
    store
        .mark_stage1_job_succeeded(
            thread_id,
            &ownership_token,
            metadata.updated_at.timestamp(),
            "summary",
            /*rollout_slug*/ None,
        )
        .await?;
    db.clear_all_memory_data().await?;
    assert!(
        store
            .list_stage1_outputs_for_global(/*n*/ 10)
            .await?
            .is_empty()
    );
    assert!(db.get_thread(thread_id).await?.is_some());
    db.close().await;
    assert!(StateRuntime::clear_memory_data_in_sqlite_home(&sqlite).await?);
    tokio::fs::remove_dir_all(home).await?;
    Ok(())
}
