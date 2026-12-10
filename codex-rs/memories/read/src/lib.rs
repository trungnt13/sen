//! Read-path helpers for Codex memories.
//!
//! This crate owns memory citation parsing and telemetry
//! classification for read access to the memory folder. It intentionally does
//! not depend on the memory write pipeline.

pub mod citations;
mod metrics;
pub mod usage;

use codex_protocol::MEMORIES_DIRECTORY;
use codex_utils_absolute_path::AbsolutePathBuf;

pub fn memory_root(codex_home: &AbsolutePathBuf) -> AbsolutePathBuf {
    codex_home.join(MEMORIES_DIRECTORY)
}
