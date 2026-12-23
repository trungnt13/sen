use std::io;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;

use serde::de::DeserializeOwned;

use crate::RolloutItem;
use crate::RolloutLine;

const READ_CHUNK_SIZE: usize = 64 * 1024;

#[derive(Debug)]
pub enum ScanOutcome<T> {
    /// The record was valid JSON and deserialized as the requested type.
    Parsed(T),
    /// The record was not valid JSON for the requested type.
    #[allow(dead_code)]
    Rejected(serde_json::Error),
}

/// Read-only scanner for newline-delimited JSON records, starting from the end.
pub struct ReverseJsonlScanner<R> {
    reader: R,
    next_chunk_end: u64,
    read_floor: u64,
    chunk_position: usize,
    chunk: Vec<u8>,
    record_reversed: Vec<u8>,
    max_record_bytes: Option<usize>,
    discarding_oversized_record: bool,
}

impl<R> ReverseJsonlScanner<R>
where
    R: Read + Seek,
{
    pub fn new(mut reader: R) -> io::Result<Self> {
        let next_chunk_end = reader.seek(SeekFrom::End(0))?;
        Self::new_at(reader, next_chunk_end)
    }

    /// Creates a reverse scanner whose logical end is the given byte offset.
    ///
    /// This lets callers scan a frozen JSONL prefix without reading records appended after that
    /// prefix was captured.
    pub fn new_at(mut reader: R, end_byte_offset: u64) -> io::Result<Self> {
        let file_len = reader.seek(SeekFrom::End(0))?;
        if end_byte_offset > file_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "reverse JSONL scan end is past the file",
            ));
        }
        Ok(Self {
            reader,
            next_chunk_end: end_byte_offset,
            read_floor: 0,
            chunk_position: 0,
            chunk: vec![0; READ_CHUNK_SIZE],
            record_reversed: Vec::new(),
            max_record_bytes: None,
            discarding_oversized_record: false,
        })
    }

    /// Skips records larger than the configured limit without buffering or parsing them.
    pub fn with_max_record_bytes(mut self, max_record_bytes: usize) -> Self {
        self.max_record_bytes = Some(max_record_bytes);
        self
    }

    /// Bound a best-effort continuation without reopening the file. The last
    /// chunk can cross the limit; an unfinished record is never returned.
    pub fn limit_lookback(&mut self, bytes: u64) {
        self.read_floor = self.next_chunk_end.saturating_sub(bytes);
    }

    /// Scans the next nonblank record.
    ///
    /// I/O failures are returned as [`Err`]. Invalid JSON records are returned as
    /// [`ScanOutcome::Rejected`], and the scanner remains usable.
    pub fn scan_next<T>(&mut self) -> io::Result<Option<ScanOutcome<T>>>
    where
        T: DeserializeOwned,
    {
        self.scan_next_with(|bytes| serde_json::from_slice(bytes))
    }

    /// Scans the next rollout record through the canonical persisted JSON decoder.
    pub fn scan_next_rollout_line(&mut self) -> io::Result<Option<ScanOutcome<RolloutLine>>> {
        self.scan_next_with(crate::parse_rollout_line_bytes)
    }

    /// Reads an item for model reconstruction, omitting display-only tool data.
    /// Use [`Self::scan_next_rollout_line`] for the full transcript.
    pub fn scan_next_model_context_item(&mut self) -> io::Result<Option<ScanOutcome<RolloutItem>>> {
        self.scan_next_with(crate::model_context::parse_model_context_line)
    }

    fn scan_next_with<T>(
        &mut self,
        decode: impl Fn(&[u8]) -> serde_json::Result<T>,
    ) -> io::Result<Option<ScanOutcome<T>>> {
        loop {
            if self.chunk_position == 0 {
                if self.next_chunk_end <= self.read_floor {
                    return Ok(None);
                }

                let read_size = usize::try_from(self.next_chunk_end.min(READ_CHUNK_SIZE as u64))
                    .map_err(io::Error::other)?;
                self.next_chunk_end -= read_size as u64;
                self.reader.seek(SeekFrom::Start(self.next_chunk_end))?;
                self.reader.read_exact(&mut self.chunk[..read_size])?;
                self.chunk_position = read_size;
            }

            let chunk = &self.chunk[..self.chunk_position];
            let newline_position = memchr::memrchr(b'\n', chunk);
            let fragment = &chunk[newline_position.map_or(0, |position| position + 1)..];
            self.chunk_position = newline_position.unwrap_or(0);
            let record_complete = newline_position.is_some() || self.next_chunk_end == 0;

            if self.discarding_oversized_record {
                self.discarding_oversized_record = !record_complete;
                continue;
            }
            if self.max_record_bytes.is_some_and(|max_record_bytes| {
                self.record_reversed.len().saturating_add(fragment.len()) > max_record_bytes
            }) {
                self.record_reversed.clear();
                self.discarding_oversized_record = !record_complete;
                continue;
            }

            let outcome = if record_complete && self.record_reversed.is_empty() {
                Self::parse_record(fragment, &decode)
            } else {
                self.record_reversed.extend(fragment.iter().rev().copied());
                if !record_complete {
                    continue;
                }
                self.finish_record(&decode)
            };
            if let Some(outcome) = outcome {
                return Ok(Some(outcome));
            }
        }
    }

    fn finish_record<T>(
        &mut self,
        decode: &impl Fn(&[u8]) -> serde_json::Result<T>,
    ) -> Option<ScanOutcome<T>> {
        self.record_reversed.reverse();
        let outcome = Self::parse_record(&self.record_reversed, decode);
        self.record_reversed.clear();
        outcome
    }

    fn parse_record<T>(
        record: &[u8],
        decode: &impl Fn(&[u8]) -> serde_json::Result<T>,
    ) -> Option<ScanOutcome<T>> {
        if record.iter().all(u8::is_ascii_whitespace) {
            None
        } else {
            Some(match decode(record) {
                Ok(value) => ScanOutcome::Parsed(value),
                Err(error) => ScanOutcome::Rejected(error),
            })
        }
    }
}

#[cfg(test)]
#[path = "reverse_jsonl_scanner_tests.rs"]
mod tests;
