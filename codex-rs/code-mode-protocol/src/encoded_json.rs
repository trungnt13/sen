//! JSON that can pass directly to V8 without allocating a Rust object tree.

use serde::Deserialize;
use serde::de::MapAccess;
use serde::de::SeqAccess;
use serde::de::Visitor;

/// Validate one JSON document with the same depth and string checks as Value,
/// without allocating a collection for each object and array.
pub fn validate_json(json: &str) -> serde_json::Result<()> {
    if is_plain_json(json.as_bytes()) {
        return Ok(());
    }
    serde_json::from_str::<Check>(json).map(|_| ())
}

/// Validate incoming schemas before discarding them at the host boundary. The
/// exact fallback retains the deserializer's treatment of private serde keys.
pub fn validate_wire_json(bytes: &[u8]) -> serde_json::Result<()> {
    if is_plain_json(bytes) {
        return Ok(());
    }
    serde_json::from_slice::<serde_json::Value>(bytes).map(|_| ())
}

// A conservative fast path. Private serde keys, Unicode escapes in keys, and
// numbers whose interpretation may depend on serde's features go to the exact
// deserializer; no invalid or ambiguous payload is admitted by this predicate.
pub(crate) fn is_plain_json(bytes: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    let string_span = if std::arch::is_x86_feature_detected!("avx2") {
        ascii_string_span_avx2
    } else {
        ascii_string_span
    };
    #[cfg(not(target_arch = "x86_64"))]
    let string_span = ascii_string_span;
    let mut parse = PlainJson { bytes, string_span };
    parse.value(/*depth*/ 0) && parse.skip_space().is_none()
}

struct PlainJson<'a> {
    bytes: &'a [u8],
    string_span: unsafe fn(&[u8]) -> usize,
}

impl PlainJson<'_> {
    fn skip_space(&mut self) -> Option<u8> {
        while matches!(self.bytes.first(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.bytes = &self.bytes[1..];
        }
        self.bytes.first().copied()
    }

    fn take(&mut self, prefix: &[u8]) -> bool {
        if let Some(rest) = self.bytes.strip_prefix(prefix) {
            self.bytes = rest;
            true
        } else {
            false
        }
    }

    fn value(&mut self, depth: u8) -> bool {
        match self.skip_space() {
            Some(kind @ (b'{' | b'[')) if depth < 127 => {
                let (close, object) = if kind == b'{' {
                    (b'}', true)
                } else {
                    (b']', false)
                };
                self.bytes = &self.bytes[1..];
                if self.skip_space() == Some(close) {
                    self.bytes = &self.bytes[1..];
                    return true;
                }
                loop {
                    if object {
                        self.skip_space();
                        if !self.string(/*key*/ true) || self.skip_space() != Some(b':') {
                            return false;
                        }
                        self.bytes = &self.bytes[1..];
                    }
                    match (self.value(depth + 1), self.skip_space()) {
                        (true, Some(b',')) => self.bytes = &self.bytes[1..],
                        (true, Some(byte)) if byte == close => {
                            self.bytes = &self.bytes[1..];
                            return true;
                        }
                        _ => return false,
                    }
                }
            }
            Some(b'"') => self.string(/*key*/ false),
            Some(b't') => self.take(b"true"),
            Some(b'f') => self.take(b"false"),
            Some(b'n') => self.take(b"null"),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => false,
        }
    }

    fn take_digits(&mut self) -> &[u8] {
        let count = self
            .bytes
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let (digits, rest) = self.bytes.split_at(count);
        self.bytes = rest;
        digits
    }

    fn number(&mut self) -> bool {
        self.take(b"-");
        if self.take(b"0") {
            if matches!(self.bytes.first(), Some(b'0'..=b'9')) {
                return false;
            }
        } else if !(1..=15).contains(&self.take_digits().len()) {
            return false;
        }
        if self.take(b".") && !(1..=15).contains(&self.take_digits().len()) {
            return false;
        }
        if self.take(b"e") || self.take(b"E") {
            let negative = self.take(b"-");
            if !negative {
                self.take(b"+");
            }
            let digits = self.take_digits();
            if !(1..=3).contains(&digits.len()) {
                return false;
            }
            // With up to 15 integer digits this cannot overflow serde's f64.
            if digits.len() == 3 && digits > b"290".as_slice() {
                return false;
            }
        }
        true
    }

    fn string(&mut self, key: bool) -> bool {
        if !self.take(b"\"") || (key && self.bytes.starts_with(b"$serde_json::private::")) {
            return false;
        }
        loop {
            // SAFETY: this is either the scalar function or a detected AVX2 implementation.
            let len = unsafe { (self.string_span)(self.bytes) };
            self.bytes = &self.bytes[len..];
            match self.bytes {
                [b'"', rest @ ..] => {
                    self.bytes = rest;
                    return true;
                }
                [
                    b'\\',
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't',
                    rest @ ..,
                ] => {
                    self.bytes = rest;
                }
                [b'\\', b'u', rest @ ..] if !key => {
                    let Some((code, rest)) = take_hex_quad(rest) else {
                        return false;
                    };
                    self.bytes = match code {
                        0xd800..=0xdbff => {
                            let [b'\\', b'u', tail @ ..] = rest else {
                                return false;
                            };
                            let Some((0xdc00..=0xdfff, tail)) = take_hex_quad(tail) else {
                                return false;
                            };
                            tail
                        }
                        0xdc00..=0xdfff => return false,
                        _ => rest,
                    };
                }
                [byte @ 0x80..=0xff, ..] => {
                    let width = byte.leading_ones() as usize;
                    if !(2..=4).contains(&width)
                        || !self
                            .bytes
                            .get(..width)
                            .is_some_and(|bytes| std::str::from_utf8(bytes).is_ok())
                    {
                        return false;
                    }
                    self.bytes = &self.bytes[width..];
                }
                _ => return false,
            }
        }
    }
}

fn take_hex_quad(bytes: &[u8]) -> Option<(u16, &[u8])> {
    let (hex, rest) = bytes.split_at_checked(/*mid*/ 4)?;
    let code = hex.iter().try_fold(0u16, |code, byte| {
        Some((code << 4) | char::from(*byte).to_digit(/*radix*/ 16)? as u16)
    })?;
    Some((code, rest))
}

fn ascii_string_span(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|byte| !matches!(byte, b' '..=b'!' | b'#'..=b'[' | b']'..=0x7f))
        .unwrap_or(bytes.len())
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn ascii_string_span_avx2(bytes: &[u8]) -> usize {
    use std::arch::x86_64::*;

    // Most object keys are short. Avoid SIMD setup for the common short prefix;
    // on large string values the vectors skip over quotes, escapes, and non-ASCII.
    let prefix = bytes.len().min(8);
    let start = ascii_string_span(&bytes[..prefix]);
    if start < prefix {
        return start;
    }
    let mut index = start;
    while let Some(chunk) = bytes.get(index..index + 32) {
        // SAFETY: the unaligned load touches only the checked 32-byte subslice.
        let vector = unsafe { _mm256_loadu_si256(chunk.as_ptr().cast()) };
        let control_or_non_ascii = _mm256_cmpgt_epi8(_mm256_set1_epi8(0x20), vector);
        let quote = _mm256_cmpeq_epi8(vector, _mm256_set1_epi8(b'"' as i8));
        let escape = _mm256_cmpeq_epi8(vector, _mm256_set1_epi8(b'\\' as i8));
        let stop = _mm256_movemask_epi8(_mm256_or_si256(
            control_or_non_ascii,
            _mm256_or_si256(quote, escape),
        ));
        if stop != 0 {
            return index + stop.trailing_zeros() as usize;
        }
        index += 32;
    }
    index + ascii_string_span(&bytes[index..])
}

// IgnoredAny and RawValue skip the recursion limit and accept unpaired surrogates.
// Visit every value through the normal deserializer, but retain only the source.
struct Check;

impl<'de> Deserialize<'de> for Check {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Check)
    }
}

impl<'de> Visitor<'de> for Check {
    type Value = Self;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self, A::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self, A::Error> {
        while map.next_entry::<Self, Self>()?.is_some() {}
        Ok(self)
    }
}

#[cfg(test)]
#[path = "encoded_json_tests.rs"]
mod tests;
