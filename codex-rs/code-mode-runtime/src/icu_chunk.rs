//! Placement of ICU data items, shared by the build script and the runtime loader.

/// Where the host keeps one ICU data item.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IcuChunk {
    /// Mapped from the binary: root and English data.
    Eager,
    /// Compressed: the core file of every other language. V8 opens all of them to list the
    /// supported locales.
    Locales,
    /// Compressed: sort orders of other languages. V8 also reads these to list collator locales.
    Collation,
    /// Compressed: currency, unit, zone and display names in other languages, and number spelling.
    Names,
    /// Compressed: dictionaries and rules for word, line and title breaking.
    Breaking,
    /// Left out: converters, transliteration, confusables and character names, which JavaScript
    /// cannot reach.
    Omitted,
}

/// Classifies an ICU table-of-contents name such as "icudt78l/coll/de.res".
pub(crate) fn icu_chunk(name: &str) -> IcuChunk {
    let item = name.split_once('/').map_or(name, |(_, item)| item);
    let (tree, file) = item.rsplit_once('/').unwrap_or(("", item));
    let (stem, extension) = file.rsplit_once('.').unwrap_or((file, ""));
    if tree == "translit"
        || matches!(extension, "cnv" | "cfu")
        || matches!(file, "cnvalias.icu" | "unames.icu")
    {
        return IcuChunk::Omitted;
    }
    if extension == "dict"
        || extension == "brk" && (stem.starts_with("line") || stem.starts_with("title"))
    {
        return IcuChunk::Breaking;
    }
    if tree == "rbnf" {
        return IcuChunk::Names;
    }
    let language = stem.split('_').next().unwrap_or(stem);
    let is_language =
        matches!(language.len(), 2 | 3) && language.bytes().all(|b| b.is_ascii_lowercase());
    match tree {
        _ if extension != "res" || !is_language || language == "en" => IcuChunk::Eager,
        "" => IcuChunk::Locales,
        "coll" => IcuChunk::Collation,
        _ => IcuChunk::Names,
    }
}
