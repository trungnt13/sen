//! Standalone executor entry point; startup and sandbox dispatch are shared with Codex.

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
static MALLOC_CONF: &u8 = match option_env!("ASM_BUILD_VARIANT") {
    // The standalone executor makes small, short-lived allocations on several
    // threads. Limit the number of freed objects each thread keeps per size.
    Some(variant) if matches!(variant.as_bytes(), b"x86-64-v3-pgo") => {
        &b"narenas:1,dirty_decay_ms:1000,muzzy_decay_ms:0,tcache_max:512,tcache_nslots_small_min:4,tcache_nslots_small_max:16,lg_tcache_nslots_mul:0\0"[0]
    }
    _ => &b"narenas:2,dirty_decay_ms:1000,muzzy_decay_ms:0,tcache_max:4096\0"[0],
};

fn main() -> anyhow::Result<()> {
    // SAFETY: no runtime or helper threads have started.
    unsafe { codex_arg0::discard_pane_credentials() };

    #[cfg(target_os = "linux")]
    codex_arg0::reexec_with_process_name("sen-exec-server");
    codex_build_info::initialize!();
    codex_exec_server_cli::run_standalone()
}
