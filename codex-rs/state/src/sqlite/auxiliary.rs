use super::GOALS_DB;
use super::MEMORIES_DB;
use super::QUEUE_DB;
use super::RuntimeDbSpec;
use super::SqliteConfig;
use crate::DbTelemetry;
use crate::migrations::runtime_goals_migrator;
use crate::migrations::runtime_memories_migrator;
use crate::migrations::runtime_queue_migrator;
use crate::runtime::recovery::RuntimeDbInitError;
use sqlx::SqlitePool;
use sqlx::migrate::Migrator;
use std::io::ErrorKind;
use std::pin::Pin;
use tokio::sync::OnceCell;

#[derive(Clone, Copy)]
pub(crate) enum AuxiliaryDbKind {
    Goals,
    Memories,
    Queue,
}

pub(crate) struct AuxiliaryDb {
    sqlite: SqliteConfig,
    spec: RuntimeDbSpec,
    migrator: fn() -> Migrator,
    // An initialized None marks shutdown, not the absence of a file.
    pub(super) pool: OnceCell<Option<SqlitePool>>,
}

impl AuxiliaryDb {
    pub(crate) fn new(sqlite: &SqliteConfig, kind: AuxiliaryDbKind) -> Self {
        let (spec, migrator): (RuntimeDbSpec, fn() -> Migrator) = match kind {
            AuxiliaryDbKind::Goals => (GOALS_DB, runtime_goals_migrator),
            AuxiliaryDbKind::Memories => (MEMORIES_DB, runtime_memories_migrator),
            AuxiliaryDbKind::Queue => (QUEUE_DB, runtime_queue_migrator),
        };
        Self {
            sqlite: sqlite.clone(),
            spec,
            migrator,
            pool: OnceCell::new(),
        }
    }

    pub(crate) async fn open_existing(&self) -> anyhow::Result<Option<&SqlitePool>> {
        self.open_existing_with_telemetry(/*telemetry_override*/ None)
            .await
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn open_existing_with_telemetry<'a>(
        &'a self,
        telemetry_override: Option<&'a dyn DbTelemetry>,
    ) -> anyhow::Result<Option<&'a SqlitePool>> {
        if let Some(pool) = self.pool.get() {
            return pool
                .as_ref()
                .map(Some)
                .ok_or(sqlx::Error::PoolClosed.into());
        }
        let path = self.spec.path(&self.sqlite);
        // Ignore only a missing entry. Broken links and other unusable files must
        // still go through the same SQLite open path as existing databases.
        match tokio::fs::symlink_metadata(&path).await {
            Ok(_) => self.open_with_telemetry(telemetry_override).await.map(Some),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(RuntimeDbInitError::new(self.spec.label, "inspect", &path, error.into()).into())
            }
        }
    }

    pub(crate) async fn open(&self) -> anyhow::Result<&SqlitePool> {
        if let Some(pool) = self.pool.get() {
            return pool.as_ref().ok_or(sqlx::Error::PoolClosed.into());
        }
        self.open_with_telemetry(/*telemetry_override*/ None).await
    }

    fn open_with_telemetry<'a>(
        &'a self,
        telemetry_override: Option<&'a dyn DbTelemetry>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<&'a SqlitePool>> + Send + 'a>> {
        // Keep SQLite initialization and migration futures out of every store caller.
        Box::pin(async move {
            let pool = self
                .pool
                .get_or_try_init(|| async {
                    self.sqlite
                        .open_runtime_db(self.spec, &(self.migrator)(), telemetry_override)
                        .await
                        .map(Some)
                })
                .await?;
            pool.as_ref().ok_or(sqlx::Error::PoolClosed.into())
        })
    }

    pub(crate) async fn close(&self) {
        if let Some(pool) = self.pool.get_or_init(|| async { None }).await {
            pool.close().await;
        }
    }
}
