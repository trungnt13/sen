//! Share command output between consumers without changing its wire representation.

use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde::Serializer;
use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

/// Aggregated stdout and stderr. Wire consumers always send and receive plain strings.
#[derive(Clone, Default)]
pub struct CommandExecutionOutput(Arc<Storage>);

#[derive(Clone)]
enum Storage {
    Plain(String),
    Compressed {
        bytes: Box<[u8]>,
        text_len: usize,
        line_count: usize,
    },
}

impl Default for Storage {
    fn default() -> Self {
        Self::Plain(String::new())
    }
}

impl CommandExecutionOutput {
    /// Call only on finalized output, before cloning the value into retained views.
    pub fn compress(&mut self) {
        const MIN_BYTES: usize = 4096;
        let Storage::Plain(text) = self.0.as_ref() else {
            return;
        };
        let text_len = text.len();
        if text_len < MIN_BYTES {
            return;
        }
        let Ok(bytes) = zstd::bulk::compress(text.as_bytes(), /*level*/ 1) else {
            return;
        };
        if bytes.len() < text_len - text_len / 4 {
            self.0 = Arc::new(Storage::Compressed {
                bytes: bytes.into_boxed_slice(),
                text_len,
                line_count: text.lines().count(),
            });
        }
    }

    pub fn text(&self) -> Cow<'_, str> {
        match self.0.as_ref() {
            Storage::Plain(text) => Cow::Borrowed(text),
            Storage::Compressed {
                bytes, text_len, ..
            } => Cow::Owned(decode(bytes, *text_len)),
        }
    }

    pub fn into_string(self) -> String {
        match Arc::try_unwrap(self.0) {
            Ok(Storage::Plain(text)) => text,
            Ok(Storage::Compressed {
                bytes, text_len, ..
            }) => decode(&bytes, text_len),
            Err(storage) => Self(storage).text().into_owned(),
        }
    }

    pub fn line_count(&self) -> usize {
        match self.0.as_ref() {
            Storage::Plain(text) => text.lines().count(),
            Storage::Compressed { line_count, .. } => *line_count,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len_bytes() == 0
    }

    fn len_bytes(&self) -> usize {
        match self.0.as_ref() {
            Storage::Plain(text) => text.len(),
            Storage::Compressed { text_len, .. } => *text_len,
        }
    }

    pub(crate) fn make_mut(&mut self) -> &mut String {
        if matches!(self.0.as_ref(), Storage::Compressed { .. }) {
            *self = Self::from(self.text().into_owned());
        }
        let Storage::Plain(text) = Arc::make_mut(&mut self.0) else {
            unreachable!("command output was restored to plain text");
        };
        text
    }
}

impl From<String> for CommandExecutionOutput {
    fn from(text: String) -> Self {
        Self(Arc::new(Storage::Plain(text)))
    }
}

impl From<&str> for CommandExecutionOutput {
    fn from(text: &str) -> Self {
        Self::from(text.to_owned())
    }
}

impl PartialEq for CommandExecutionOutput {
    fn eq(&self, other: &Self) -> bool {
        if Arc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        if self.len_bytes() != other.len_bytes() {
            return false;
        }
        matches!(
            (self.0.as_ref(), other.0.as_ref()),
            (Storage::Compressed { bytes: left, .. }, Storage::Compressed { bytes: right, .. })
                if left == right
        ) || self.text() == other.text()
    }
}

impl Eq for CommandExecutionOutput {}

impl fmt::Debug for CommandExecutionOutput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.text(), formatter)
    }
}

// Only the successful encoder above can construct compressed storage. A failure is an
// invariant violation, not an empty or truncated command result.
fn decode(bytes: &[u8], text_len: usize) -> String {
    let decoded =
        zstd::bulk::decompress(bytes, text_len).expect("in-memory command output must decode");
    String::from_utf8(decoded).expect("decoded command output must be UTF-8")
}

impl Serialize for CommandExecutionOutput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text())
    }
}

impl<'de> Deserialize<'de> for CommandExecutionOutput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::from)
    }
}
