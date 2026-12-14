use std::time::Duration;

use clap::Parser;
use codex_otel::BlockingHttpService;
use codex_otel::OtelProvider;
use codex_otel_trace_websocket::TraceWebSocket;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[cfg(all(
    target_os = "linux",
    target_env = "musl",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[cfg(all(
    target_os = "linux",
    target_env = "musl",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
// Override jemalloc's weak const char * symbol with a thin pointer, not a byte array.
#[unsafe(export_name = "_rjem_malloc_conf")]
static MALLOC_CONF: &u8 = &b"narenas:2,dirty_decay_ms:10,muzzy_decay_ms:0,tcache_max:32768\0"[0];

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
