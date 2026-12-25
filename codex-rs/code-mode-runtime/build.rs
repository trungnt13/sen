//! Splits ICU data so the host maps English and unpacks other languages on first use.

#[path = "src/icu_chunk.rs"]
mod icu_chunk;

use icu_chunk::IcuChunk;
use icu_chunk::icu_chunk;
use std::error::Error;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icu_chunk.rs");
    println!("cargo:rerun-if-changed=src/icu_fallback.c");
    let mut fallback = cc::Build::new();
    fallback.file("src/icu_fallback.c");
    if std::env::var("CARGO_CFG_TARGET_ENV")? == "msvc" {
        // The linker finds the fallback only if it always reads this object.
        fallback.link_lib_modifier("+whole-archive");
    }
    fallback.compile("codex_icu_fallback");
    let out = PathBuf::from(std::env::var("OUT_DIR")?);
    let icu = deno_core_icudata::ICU_DATA;
    std::fs::write(out.join("icu_eager.dat"), package(icu, IcuChunk::Eager)?)?;
    for (file, chunk) in [
        ("icu_locales.zst", IcuChunk::Locales),
        ("icu_collation.zst", IcuChunk::Collation),
        ("icu_names.zst", IcuChunk::Names),
        ("icu_breaking.zst", IcuChunk::Breaking),
    ] {
        let data = zstd::bulk::compress(&package(icu, chunk)?, /*level*/ 19)?;
        std::fs::write(out.join(file), data)?;
    }
    Ok(())
}

/// Rewrites an ICU "CmnD" package with only the items that belong to one chunk.
///
/// A package is a header, an item count, (name, data) offset pairs sorted by name, the names and
/// then the 16-byte aligned data. Offsets start at the count.
fn package(icu: &[u8], chunk: IcuChunk) -> Result<Vec<u8>, Box<dyn Error>> {
    let header = usize::from(u16::from_le_bytes([icu[0], icu[1]]));
    let body = &icu[header..];
    let word = |at: usize| -> Result<usize, Box<dyn Error>> {
        let bytes = body.get(at..at + 4).ok_or("truncated ICU table")?;
        Ok(u32::from_le_bytes(bytes.try_into()?) as usize)
    };
    let count = word(0)?;
    let mut items = Vec::new();
    for index in 0..count {
        let name = &body[word(4 + 8 * index)?..];
        let name = &name[..name
            .iter()
            .position(|b| *b == 0)
            .ok_or("unterminated name")?];
        let start = word(8 + 8 * index)?;
        let end = if index + 1 < count {
            word(16 + 8 * index)?
        } else {
            body.len()
        };
        if icu_chunk(std::str::from_utf8(name)?) == chunk {
            items.push((name, &body[start..end]));
        }
    }

    let mut table = u32::try_from(items.len())?.to_le_bytes().to_vec();
    let mut names = Vec::new();
    let mut data = Vec::new();
    let names_at = 4 + 8 * items.len();
    let names_len: usize = items.iter().map(|(name, _)| name.len() + 1).sum();
    let data_at = (header + names_at + names_len).next_multiple_of(16) - header;
    for (name, bytes) in items {
        table.extend(u32::try_from(names_at + names.len())?.to_le_bytes());
        table.extend(u32::try_from(data_at + data.len())?.to_le_bytes());
        names.extend(name);
        names.push(0);
        data.extend(bytes);
        data.resize(data.len().next_multiple_of(16), 0);
    }
    let mut package = icu[..header].to_vec();
    package.extend(table);
    package.extend(names);
    package.resize(header + data_at, 0);
    package.extend(data);
    Ok(package)
}
