//! Refresh a loaded thread without starting or changing the local daemon.

use crate::AppServerTarget;
use crate::app_server_session::AppServerSession;
use crate::app_server_session::ThreadParamsMode;
use crate::backend_id::BackendId;
use codex_app_server_protocol::ThreadLoadedListParams;
use codex_app_server_protocol::ThreadRefreshResponse;
use color_eyre::eyre::Result;
use color_eyre::eyre::WrapErr;
use color_eyre::eyre::bail;

/// Run a refresh on the local daemon without performing any startup or fallback.
#[tracing::instrument]
pub async fn run_session_refresh_command(
    thread_id: Option<String>,
) -> Result<ThreadRefreshResponse> {
    let endpoint = super::resolve_remote_addr("unix://")?;
    let client = crate::app_server_connection::connect(&AppServerTarget::LocalDaemon {
        endpoint,
        allow_embedded_fallback: false,
    })
    .await
    .wrap_err(
        "sen refresh requires a running local app-server daemon; in an embedded TUI, use /refresh",
    )?;
    let mut app_server =
        AppServerSession::new(BackendId::new(), client, ThreadParamsMode::Embedded);
    let thread_id = match thread_id {
        Some(thread_id) => thread_id,
        None => {
            let loaded = app_server
                .thread_loaded_list(ThreadLoadedListParams {
                    limit: Some(2),
                    ..Default::default()
                })
                .await?;
            match (loaded.data.as_slice(), loaded.next_cursor) {
                ([thread_id], None) => thread_id.clone(),
                ([], None) => {
                    bail!("No loaded threads. Open the thread you want to refresh and retry.");
                }
                _ => {
                    bail!(
                        "Multiple loaded threads. Get the ID with /status in Desktop and run sen refresh <THREAD_ID>."
                    );
                }
            }
        }
    };
    app_server.thread_refresh(thread_id).await
}
