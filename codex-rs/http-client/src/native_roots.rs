//! Coalesce overlapping Rustls root reads. Later callers always reload.
//! macOS pools separately compare platform trust before reusing a connection.
//! Linux clients share decoded roots until a certificate file changes.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::Weak;

use rustls::RootCertStore;

/// Serialized macOS trust settings. Each domain is compared separately on reuse.
#[cfg(target_os = "macos")]
#[derive(PartialEq, Eq)]
pub(crate) struct PlatformTrust {
    user: Box<[u8]>,
    admin: Box<[u8]>,
    system: Box<[u8]>,
}

#[cfg(target_os = "macos")]
pub(crate) fn platform_trust() -> Option<PlatformTrust> {
    // SecTrustSettingsDomain values from Security.framework.
    const USER: u32 = 0;
    const ADMIN: u32 = 1;
    const SYSTEM: u32 = 2;

    Some(PlatformTrust {
        user: trust_settings(USER)?,
        admin: trust_settings(ADMIN)?,
        system: trust_settings(SYSTEM)?,
    })
}

#[cfg(target_os = "macos")]
fn trust_settings(domain: u32) -> Option<Box<[u8]>> {
    use system_configuration::core_foundation::base::TCFType;
    use system_configuration::core_foundation::data::CFData;
    use system_configuration::core_foundation::data::CFDataRef;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecTrustSettingsCreateExternalRepresentation(domain: u32, data: *mut CFDataRef) -> i32;
    }
    let mut data = std::ptr::null();
    // SAFETY: A successful call returns retained CFData, released by the wrapper.
    let status = unsafe { SecTrustSettingsCreateExternalRepresentation(domain, &mut data) };
    match status {
        0 if !data.is_null() => {
            let data = unsafe { CFData::wrap_under_create_rule(data) };
            Some(data.bytes().into())
        }
        -25263 => Some(Box::default()), // errSecNoTrustSettings
        _ => None,
    }
}

#[derive(Default)]
struct NativeRootsLoader {
    in_flight: Mutex<Weak<OnceLock<Arc<RootCertStore>>>>,
}

impl NativeRootsLoader {
    fn load(&self, load: impl FnOnce() -> RootCertStore) -> Arc<RootCertStore> {
        let pending = {
            let mut in_flight = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match in_flight
                .upgrade()
                .filter(|pending| pending.get().is_none())
            {
                Some(pending) => pending,
                None => {
                    let pending = Arc::new(OnceLock::new());
                    *in_flight = Arc::downgrade(&pending);
                    pending
                }
            }
        };
        Arc::clone(pending.get_or_init(|| Arc::new(load())))
    }
}

pub(crate) fn load() -> Arc<RootCertStore> {
    // rustls-native-certs treats these as overrides of the platform store.
    // Preserve fresh file reads even when several callers construct clients together.
    if std::env::var_os("SSL_CERT_FILE").is_some() || std::env::var_os("SSL_CERT_DIR").is_some() {
        return Arc::new(load_roots());
    }
    static LOADER: NativeRootsLoader = NativeRootsLoader {
        in_flight: Mutex::new(Weak::new()),
    };
    LOADER.load(load_roots)
}

fn load_roots() -> RootCertStore {
    let rustls_native_certs::CertificateResult { certs, errors, .. } =
        rustls_native_certs::load_native_certs();
    if !errors.is_empty() {
        tracing::warn!(
            native_root_error_count = errors.len(),
            "encountered errors while loading native root certificates"
        );
    }
    let mut roots = RootCertStore::empty();
    let _ = roots.add_parsable_certificates(certs);
    roots
}

/// Identifies one version of a certificate file or directory, following links.
#[cfg(target_os = "linux")]
#[derive(PartialEq, Eq)]
struct FileVersion {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

/// Lists the versions of the platform certificate files. Including their directory also
/// reveals a file that was added and removed again. Returns `None` if any of them, such as
/// the target of a link, cannot be checked.
#[cfg(target_os = "linux")]
fn file_versions() -> Option<Vec<FileVersion>> {
    use std::os::unix::fs::MetadataExt;

    let openssl_probe::ProbeResult {
        cert_file,
        cert_dir,
        ..
    } = openssl_probe::probe();
    let mut paths = Vec::from_iter(cert_file);
    for dir in cert_dir {
        for entry in std::fs::read_dir(&dir).ok()? {
            paths.push(entry.ok()?.path());
        }
        paths.push(dir);
    }
    paths
        .into_iter()
        .map(|path| {
            let file = std::fs::metadata(path).ok()?;
            Some(FileVersion {
                device: file.dev(),
                inode: file.ino(),
                size: file.size(),
                modified: (file.mtime(), file.mtime_nsec()),
                changed: (file.ctime(), file.ctime_nsec()),
            })
        })
        .collect()
}

/// Returns the platform roots for a new HTTP client, or `None` if reqwest must load them.
///
/// Reading and decoding every certificate dominates the cost of building a client, and each turn
/// builds one. Checking the files is cheap and still picks up every trust change.
#[cfg(target_os = "linux")]
pub(crate) fn certificates() -> Option<Arc<[reqwest::Certificate]>> {
    type Cache = (Vec<FileVersion>, Arc<[reqwest::Certificate]>);
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
    /// Two changes this close together can get the same timestamp.
    const SETTLED_SECONDS: i64 = 2;

    // Reqwest puts configured certificates before those of the platform.
    if crate::custom_ca::has_custom_trust() {
        return None;
    }
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = std::time::UNIX_EPOCH.elapsed().ok()?.as_secs();
    let versions = file_versions()?;
    if let Some((cached, certificates)) = &*cache
        && *cached == versions
    {
        return Some(Arc::clone(certificates));
    }
    *cache = None;
    let loaded = rustls_native_certs::load_native_certs();
    if !loaded.errors.is_empty() {
        return None;
    }
    // Reqwest rejects a client with an invalid added root, but skips invalid platform roots.
    let certificates: Arc<[_]> = loaded
        .certs
        .into_iter()
        .filter(|certificate| RootCertStore::empty().add(certificate.clone()).is_ok())
        .filter_map(|certificate| reqwest::Certificate::from_der(&certificate).ok())
        .collect();
    if certificates.is_empty() {
        return None;
    }
    // Keep the roots only if these versions certainly describe what was just read.
    let settled = i64::try_from(now).ok()? - SETTLED_SECONDS;
    if versions.iter().all(|file| file.changed.0 < settled)
        && file_versions().is_some_and(|after| after == versions)
    {
        *cache = Some((versions, Arc::clone(&certificates)));
    }
    Some(certificates)
}

#[cfg(test)]
#[path = "native_roots_tests.rs"]
mod tests;
