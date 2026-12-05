use crate::ApiError;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::sync::OnceLock;

static REQUEST_AUDIT: OnceLock<Mutex<Option<File>>> = OnceLock::new();

pub(crate) enum RequestAuditTransport {
    Http,
    Websocket,
}

/// Starts process-wide capture before the standalone app server accepts requests.
/// Records logical Responses payloads before private connector enrichment.
pub fn start_responses_request_audit(path: &Path) -> io::Result<()> {
    if !cfg!(unix) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Responses request audit requires Unix file permissions",
        ));
    }
    if responses_request_audit_active() {
        return Err(io::Error::other("Responses request audit already started"));
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(b"{\"schema_version\":1}\n")?;
    REQUEST_AUDIT
        .set(Mutex::new(Some(file)))
        .map_err(|_| io::Error::other("Responses request audit already started"))
}

pub fn responses_request_audit_active() -> bool {
    REQUEST_AUDIT.get().is_some()
}

pub(crate) fn record_responses_request(
    transport: RequestAuditTransport,
    request: &[u8],
) -> Result<(), ApiError> {
    let Some(audit) = REQUEST_AUDIT.get() else {
        return Ok(());
    };
    let audit_failed = || ApiError::InvalidRequest {
        message: "Responses request audit is unavailable after a write failure".into(),
    };
    let mut audit = audit.lock().map_err(|_| audit_failed())?;
    let file = audit.as_mut().ok_or_else(audit_failed)?;
    if let Err(err) = write_request(file, transport, request) {
        // A partial line cannot be followed by more records.
        *audit = None;
        return Err(ApiError::InvalidRequest {
            message: format!("failed to write Responses request audit: {err}"),
        });
    }
    Ok(())
}

fn write_request(
    file: &mut File,
    transport: RequestAuditTransport,
    request: &[u8],
) -> io::Result<()> {
    let prefix = match transport {
        RequestAuditTransport::Http => b"{\"transport\":\"http\",\"request\":".as_slice(),
        RequestAuditTransport::Websocket => b"{\"transport\":\"websocket\",\"request\":".as_slice(),
    };
    file.write_all(prefix)?;
    // RawValue fields can contain line breaks between JSON tokens, but never inside strings.
    for chunk in request.split(|&byte| matches!(byte, b'\r' | b'\n')) {
        file.write_all(chunk)?;
    }
    file.write_all(b"}\n")
}
