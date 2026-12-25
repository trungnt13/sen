//! ICU data for V8: English is mapped from the binary, other languages unpack on first use.

use crate::icu_chunk::IcuChunk;
use crate::icu_chunk::icu_chunk;
use std::ffi::CStr;
use std::ffi::c_char;
use std::sync::OnceLock;

#[repr(C, align(16))]
struct Aligned<T: ?Sized>(T);

static EAGER: &Aligned<[u8]> =
    &Aligned(*include_bytes!(concat!(env!("OUT_DIR"), "/icu_eager.dat")));
static LOCALES: PackedIcu =
    PackedIcu::new(include_bytes!(concat!(env!("OUT_DIR"), "/icu_locales.zst")));
static COLLATION: PackedIcu = PackedIcu::new(include_bytes!(concat!(
    env!("OUT_DIR"),
    "/icu_collation.zst"
)));
static NAMES: PackedIcu =
    PackedIcu::new(include_bytes!(concat!(env!("OUT_DIR"), "/icu_names.zst")));
static BREAKING: PackedIcu = PackedIcu::new(include_bytes!(concat!(
    env!("OUT_DIR"),
    "/icu_breaking.zst"
)));

unsafe extern "C" {
    /// Added by patches/v8_icu_missing_data_callback.patch, with a fallback in icu_fallback.c.
    fn udata_setMissingDataCallback(callback: extern "C" fn(*const c_char) -> i8);
}

/// Registers the ICU data before V8 starts.
pub(crate) fn initialize_icu() -> Result<(), String> {
    v8::icu::set_common_data_78(&EAGER.0)
        .map_err(|error_code| format!("failed to initialize ICU data: {error_code}"))?;
    // SAFETY: V8 has not started, so no other thread reads the callback yet.
    unsafe { udata_setMissingDataCallback(load_missing_data) };
    Ok(())
}

/// Adds the package that holds a missing item. ICU looks the item up again when this returns 1.
/// A null name, from icu_fallback.c, adds every package.
extern "C" fn load_missing_data(name: *const c_char) -> i8 {
    if name.is_null() {
        let packages = [&LOCALES, &COLLATION, &NAMES, &BREAKING];
        return i8::from(packages.iter().all(|package| package.load()));
    }
    // SAFETY: ICU passes a NUL-terminated table-of-contents name.
    let Ok(name) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return 0;
    };
    i8::from(match icu_chunk(name) {
        IcuChunk::Locales => LOCALES.load(),
        IcuChunk::Collation => COLLATION.load(),
        IcuChunk::Names => NAMES.load(),
        IcuChunk::Breaking => BREAKING.load(),
        IcuChunk::Eager | IcuChunk::Omitted => false,
    })
}

struct PackedIcu {
    compressed: &'static [u8],
    loaded: OnceLock<bool>,
}

impl PackedIcu {
    const fn new(compressed: &'static [u8]) -> Self {
        Self {
            compressed,
            loaded: OnceLock::new(),
        }
    }

    fn load(&self) -> bool {
        *self.loaded.get_or_init(|| {
            let Ok(Some(len)) = zstd::zstd_safe::get_frame_content_size(self.compressed) else {
                return false;
            };
            let len = len as usize;
            // ICU requires 16-byte alignment and keeps the package for the process lifetime.
            let data = vec![0_u128; len.div_ceil(16)].leak();
            // SAFETY: the allocation covers len initialized bytes and u8 has no alignment needs.
            let data = unsafe { std::slice::from_raw_parts_mut(data.as_mut_ptr().cast(), len) };
            zstd::bulk::decompress_to_buffer(self.compressed, data).is_ok()
                && v8::icu::set_common_data_78(data).is_ok()
        })
    }
}
