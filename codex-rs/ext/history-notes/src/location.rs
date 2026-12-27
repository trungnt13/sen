//! Chooses the notes database and moves the one saved before the SEN name.
//!
//! Notes have no other copy. The move therefore waits until no process has the old
//! database open, and leaves a link so that clients which reconnect by the old name
//! still reach the same file.

use codex_state::SqliteConfig;
use std::fs::File;
use std::io;
use std::path::PathBuf;

const FILENAME: &str = "sen_notes/sen_notes_1.sqlite";
const OLD_FILENAME: &str = "asm_notes/asm_notes_1.sqlite";

pub(crate) struct Location {
    pub(crate) path: PathBuf,
    /// Hold until a pool is connected, so another process cannot move the file first.
    pub(crate) _lock: Option<File>,
}

pub(crate) fn exists(sqlite: &SqliteConfig) -> io::Result<bool> {
    Ok(sqlite.home().join(FILENAME).try_exists()?
        || sqlite.home().join(OLD_FILENAME).try_exists()?)
}

pub(crate) async fn locate(sqlite: &SqliteConfig) -> io::Result<Location> {
    let path = sqlite.home().join(FILENAME);
    let old = sqlite.home().join(OLD_FILENAME);
    if path.try_exists()? || !old.try_exists()? {
        return Ok(Location { path, _lock: None });
    }
    // The move needs Unix links and permissions. Elsewhere, keep the old file.
    #[cfg(not(unix))]
    return Ok(Location {
        path: old,
        _lock: None,
    });
    #[cfg(unix)]
    {
        let lock = File::create(old.with_file_name("move.lock"))?;
        let lock = tokio::task::spawn_blocking(move || lock.lock().map(|()| lock))
            .await
            .map_err(io::Error::other)??;
        if !path.try_exists()?
            && let Err(error) = move_unused(sqlite, &old, &path).await
        {
            tracing::info!(%error, "Keeping the old notes database");
            return Ok(Location {
                path: old,
                _lock: Some(lock),
            });
        }
        Ok(Location {
            path,
            _lock: Some(lock),
        })
    }
}

/// Every WAL connection holds a shared lock for its lifetime, so taking the exclusive
/// lock proves that none is open. Other journal modes cannot prove it and stay in place.
#[cfg(unix)]
async fn move_unused(
    sqlite: &SqliteConfig,
    old: &std::path::Path,
    new: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use sqlx::ConnectOptions;
    use sqlx::Connection;
    use sqlx::sqlite::SqliteConnectOptions;
    use sqlx::sqlite::SqliteLockingMode;
    use std::os::unix::fs::DirBuilderExt;

    // Apply the private path checks before touching the file.
    let (pool, _guard) = codex_state::PrivateDbPath::create(sqlite, old.to_path_buf()).await?;
    pool.close().await;
    let mut db = SqliteConnectOptions::new()
        .filename(old)
        .create_if_missing(false)
        .busy_timeout(std::time::Duration::ZERO)
        .locking_mode(SqliteLockingMode::Exclusive)
        .connect()
        .await?;
    let moved = async {
        let (busy, frames, _): (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(&mut db)
            .await?;
        // A database outside WAL mode reports -1 frames.
        if busy != 0 || frames != 0 {
            return Err("notes database is in use".into());
        }
        sqlx::query("BEGIN EXCLUSIVE").execute(&mut db).await?;
        if let Some(directory) = new.parent()
            && let Err(err) = std::fs::DirBuilder::new().mode(0o700).create(directory)
            && err.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(err.into());
        }
        std::fs::rename(old, new)?;
        // SQLite resolves the link, so an old client's pool reconnects to this file and
        // its journal. A newly started old client rejects links instead of splitting notes.
        if let Err(error) =
            std::os::unix::fs::symlink(std::path::Path::new("..").join(FILENAME), old)
        {
            tracing::warn!(%error, "Could not link the old notes path");
        }
        // SQLite keeps the journal of a renamed database. The checkpoint emptied it.
        let _ = std::fs::remove_file(old.with_extension("sqlite-wal"));
        sqlx::query("COMMIT").execute(&mut db).await?;
        Ok(())
    }
    .await;
    db.close().await?;
    moved
}
