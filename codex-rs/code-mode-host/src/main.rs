use std::time::Duration;

use clap::Parser;
use codex_otel::BlockingHttpService;
use codex_otel::OtelProvider;
use codex_otel_trace_websocket::TraceWebSocket;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

const OTEL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 5);

#[derive(Debug, Parser)]
struct Cli {
    #[arg(
        long,
        hide = true,
        conflicts_with_all = ["listen", "otel_trace_listen", "otel_trace_exporter"]
    )]
    codex_ui_plugin_process: bool,

    /// gRPC endpoint: `grpc+stdio://` (aliases `stdio` and `stdio://`) or `grpc://IP:PORT`.
    #[arg(
        long,
        value_name = "URL",
        default_value = codex_code_mode_host::DEFAULT_LISTEN_URL
    )]
    listen: String,

    /// Enable diagnostic logging controlled by RUST_LOG.
    #[arg(long, env = codex_code_mode_protocol::DIAGNOSTIC_LOG_CAPTURE_ENV)]
    diagnostic_log_capture: bool,

    /// Optional WebSocket endpoint that streams only raw OTLP trace batches.
    #[arg(long, value_name = "URL")]
    otel_trace_listen: Option<String>,

    /// Optional OTLP/HTTP JSON trace exporter endpoint, analogous to
    /// `otel.trace_exporter` in app-server configuration.
    #[arg(long, value_name = "URL", conflicts_with = "otel_trace_listen")]
    otel_trace_exporter: Option<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn run(cli: Cli) -> anyhow::Result<()> {
    let mut trace_transport = if let Some(trace_listen) = cli.otel_trace_listen.as_deref() {
        Some(TraceWebSocket::start(trace_listen).await?)
    } else {
        None
    };
    let trace_exporter_endpoint = trace_transport
        .as_ref()
        .map(TraceWebSocket::exporter_endpoint)
        .or(cli.otel_trace_exporter.as_deref());
    let otel = trace_exporter_endpoint
        .map(build_trace_provider)
        .transpose()?;
    let otel_layer = otel.as_ref().and_then(OtelProvider::tracing_layer);
    let fmt_layer = cli.diagnostic_log_capture.then(|| {
        tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .with_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
    });
    tracing_subscriber::registry()
        .with(fmt_layer)
        .with(otel_layer)
        .init();
    if let Some(trace_transport) = trace_transport.as_ref() {
        let listen_addr = trace_transport.listen_addr();
        tracing::info!("codex-code-mode-host OTEL trace websocket listening on ws://{listen_addr}");
    }
    tracing::info_span!(
        "code_mode_host.startup",
        otel.name = "code_mode_host.startup"
    )
    .in_scope(|| {});

    let main_transport = codex_code_mode_host::run_main(&cli.listen);
    let result = match trace_transport.as_mut() {
        Some(trace_transport) => tokio::select! {
            result = main_transport => result,
            result = trace_transport.wait_for_failure() => result,
        },
        None => main_transport.await,
    };
    if let Some(otel) = otel
        && let Err(error) = otel.shutdown_with_timeout(OTEL_SHUTDOWN_TIMEOUT).await
    {
        tracing::warn!(%error, "failed to finish code-mode host telemetry shutdown");
    }
    drop(trace_transport);
    result
}

fn main() -> anyhow::Result<()> {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        // SAFETY: no runtime threads have started and mallopt changes allocator tunables only.
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, /*value*/ 2)
        };
    }
    let cli = Cli::parse();
    #[cfg(target_os = "linux")]
    if std::env::args_os().next().as_deref() != Some(std::ffi::OsStr::new("sen-code-mode-host")) {
        use std::os::unix::process::CommandExt;

        let error = std::process::Command::new("/proc/self/exe")
            .arg0("sen-code-mode-host")
            .args(std::env::args_os().skip(/*n*/ 1))
            .exec();
        eprintln!("WARNING: could not set Linux command name: {error}");
    }
    #[cfg(target_os = "linux")]
    if let Err(error) = std::fs::write("/proc/self/comm", "sen-code-host") {
        eprintln!("WARNING: could not set Linux process label: {error}");
    }
    if cli.codex_ui_plugin_process {
        return codex_code_mode_runtime::run_ui_sandbox().map_err(Into::into);
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        release_idle_memory();
        codex_code_mode_runtime::set_idle_callback(release_idle_memory);
    }
    run(cli)
}

fn build_trace_provider(endpoint: &str) -> anyhow::Result<OtelProvider> {
    BlockingHttpService {
        environment: "code-mode-host",
        name: "codex-code-mode-host",
        version: env!("CARGO_PKG_VERSION"),
    }
    .traces(endpoint)
    .map_err(|error| anyhow::anyhow!("failed to build code-mode host OTEL provider: {error}"))
}

// V8 startup touches large immutable tables. Let the host fault them back
// from the page cache on demand, leaving code and writable segments alone.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn release_idle_memory() {
    // SAFETY: glibc releases only unused pages, without invalidating allocations.
    unsafe {
        libc::malloc_trim(/*pad*/ 0)
    };
    unsafe extern "C" fn visit(
        info: *mut libc::dl_phdr_info,
        _size: usize,
        _data: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: the loader supplies the main executable's headers first
        // and keeps them valid throughout this callback.
        let info = unsafe { &*info };
        let headers =
            unsafe { std::slice::from_raw_parts(info.dlpi_phdr, usize::from(info.dlpi_phnum)) };
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        for header in headers {
            if header.p_type == libc::PT_LOAD && header.p_flags == libc::PF_R {
                let base = info.dlpi_addr as usize + header.p_vaddr as usize;
                let start = base.next_multiple_of(page);
                let end = (base + header.p_filesz as usize) / page * page;
                if end > start {
                    // SAFETY: only complete file-backed pages of the read-only
                    // segment. Never discard relocated or executable pages.
                    unsafe { libc::madvise(start as *mut _, end - start, libc::MADV_DONTNEED) };
                }
            }
        }
        1
    }
    // SAFETY: the synchronous callback does not retain loader pointers.
    unsafe { libc::dl_iterate_phdr(Some(visit), std::ptr::null_mut()) };
}
