#![recursion_limit = "256"]

mod backend;
mod extension;
mod history;
mod notes;
mod requests;
mod responses;
mod tools;

pub use extension::install;
pub use notes::audit_note;

/// Remove local notes when the host permanently deletes threads.
pub async fn delete(
    sqlite: &codex_state::SqliteConfig,
    threads: &[codex_protocol::ThreadId],
) -> Result<(), String> {
    notes::delete(sqlite, threads).await
}
