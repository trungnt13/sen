use crate::cleanup;
use crate::frames;
use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use codex_utils_pty::process_group;
use serde_json::Value;
use serde_json::json;
use std::collections::VecDeque;
use std::process::ExitStatus;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Child;
use tokio::process::ChildStdin;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use uuid::Uuid;

pub(super) const STOP_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 5);

pub(super) enum StderrPolicy {
    CaptureTail,
    Discard,
}

/// Owns a native process group and reads its framed output.
pub(super) struct ExternalProcess {
    pub(super) child: Child,
    pub(super) marker: String,
    pub(super) birth: Option<cleanup::ProcessBirth>,
    cleanup_complete: bool,
    stdin: Option<ChildStdin>,
    pub(super) frames: mpsc::Receiver<Result<Value>>,
    /// Problems that SEN shows to the user without stopping the session.
    pub(super) warnings: Vec<Value>,
    stdout_reader: JoinHandle<()>,
    stderr_reader: Option<JoinHandle<std::io::Result<()>>>,
    stderr: Arc<Mutex<VecDeque<u8>>>,
    exit_status: Option<String>,
    pre_cleanup_process: Option<Value>,
    cli_version: Option<String>,
    frame_policy: frames::FramePolicy,
}

// A dropped turn future must not leave a live agent executing outside ASM's task lifetime.
pub(super) struct TurnGuard {
    pub(super) pid: Option<u32>,
    pub(super) armed: bool,
    pub(super) marker: String,
    pub(super) birth: Option<cleanup::ProcessBirth>,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        if self.armed {
            cleanup::kill_owned(self.pid, &self.marker, self.birth).unwrap_or_else(|error| {
                tracing::warn!(%error, "native descendant cleanup is incomplete");
            });
        }
    }
}

impl ExternalProcess {
    /// Starts `command` as the leader of a new process group that dies with ASM.
    pub(super) fn spawn(
        mut command: Command,
        frame_policy: frames::FramePolicy,
        stderr_policy: StderrPolicy,
    ) -> Result<Self> {
        let marker = Uuid::new_v4().to_string();
        command.env(cleanup::OWNER_ENV, &marker);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(match stderr_policy {
                StderrPolicy::CaptureTail => Stdio::piped(),
                StderrPolicy::Discard => Stdio::null(),
            })
            .kill_on_drop(/*kill_on_drop*/ true);
        #[cfg(unix)]
        {
            let parent_pid = std::process::id() as i32;
            // SAFETY: only async-signal-safe system calls run in the child.
            unsafe {
                command.pre_exec(move || {
                    process_group::set_process_group()?;
                    process_group::set_parent_death_signal(parent_pid)
                });
            }
        }
        let mut child = process_group::spawn_on_stable_thread(command)?;
        let birth = child.id().and_then(|pid| {
            cleanup::process_birth(pid).inspect_err(|error| {
                tracing::warn!(%error, "native process identity is unavailable; cleanup remains conservative");
            }).ok()
        });
        let stdin = child.stdin.take().context("native CLI stdin unavailable")?;
        let stdout = child
            .stdout
            .take()
            .context("native CLI stdout unavailable")?;
        let (sender, frames) = mpsc::channel(/*buffer*/ 32);
        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        let stdout_reader = tokio::spawn(frames::read_frames(stdout, sender, frame_policy));
        let stderr_reader = child
            .stderr
            .take()
            .map(|pipe| tokio::spawn(frames::drain_stderr(pipe, Arc::clone(&stderr))));
        Ok(Self {
            child,
            marker,
            birth,
            cleanup_complete: false,
            stdin: Some(stdin),
            frames,
            warnings: Vec::new(),
            stdout_reader,
            stderr_reader,
            stderr,
            exit_status: None,
            pre_cleanup_process: None,
            cli_version: None,
            frame_policy,
        })
    }

    pub(super) async fn send_warnings(&mut self, events: &mpsc::Sender<Value>) -> Result<()> {
        for warning in self.warnings.drain(..) {
            events
                .send(warning)
                .await
                .context("native event consumer closed")?;
        }
        Ok(())
    }

    pub(super) fn record_cli_version(&mut self, version: &Value) {
        self.cli_version = version
            .as_str()
            .map(str::trim)
            .filter(|version| !version.is_empty() && version.len() <= 128)
            .map(str::to_owned);
    }

    pub(super) fn diagnostic_snapshot(&self, failure_result: &Option<Value>) -> Value {
        let stderr = self
            .stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .copied()
            .collect::<Vec<_>>();
        json!({
            "stderr_tail": String::from_utf8_lossy(&stderr),
            "failure_result": failure_result,
            "exit_status": self.exit_status,
            "pre_cleanup_process": self.pre_cleanup_process,
            "cli_version": self.cli_version,
        })
    }

    pub(super) async fn write_frame(&mut self, frame: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&frame)?;
        if bytes.len() + 1 > self.frame_policy.input_limit(&frame) {
            bail!("native CLI input frame exceeded size limit");
        }
        bytes.push(b'\n');
        let stdin = self.stdin.as_mut().context("native CLI stdin is closed")?;
        stdin
            .write_all(&bytes)
            .await
            .context("writing native CLI input")?;
        stdin.flush().await.context("flushing native CLI input")
    }

    pub(super) fn close_stdin(&mut self) {
        self.stdin.take();
    }

    pub(super) async fn kill(&mut self) {
        if let Err(error) = self.terminate().await {
            tracing::warn!(%error, "native descendant cleanup is incomplete");
        }
    }

    pub(super) async fn terminate(&mut self) -> Result<()> {
        if self.cleanup_complete {
            return Ok(());
        }
        let pid = self.child.id();
        if self.pre_cleanup_process.is_none() {
            self.pre_cleanup_process = Some(match self.child.try_wait() {
                Ok(Some(status)) => json!({"state": "exited", "exit_status": status.to_string()}),
                Ok(None) => json!({"state": "running"}),
                Err(error) => json!({"state": "unknown", "error": error.to_string()}),
            });
        }
        let marker = self.marker.clone();
        let birth = self.birth;
        let cleanup = tokio::task::spawn_blocking(move || cleanup::kill_owned(pid, &marker, birth))
            .await
            .context("native cleanup task failed")?;
        let exit = timeout(STOP_TIMEOUT, self.child.wait())
            .await
            .context("native CLI exit after cleanup timed out")
            .and_then(|exit| exit.context("waiting for native CLI exit"));
        if let Ok(status) = &exit {
            self.exit_status = Some(status.to_string());
        }
        cleanup?;
        self.cleanup_complete = exit.is_ok();
        exit.map(|_| ())
    }

    pub(super) async fn shutdown(&mut self) -> Result<()> {
        self.close_stdin();
        self.wait_for_exit().await;
        let cleanup = self.terminate().await;
        self.wait_for_stderr().await;
        cleanup
    }

    /// Waits up to `STOP_TIMEOUT` for the leader to exit on its own.
    pub(super) async fn wait_for_exit(&mut self) -> Option<ExitStatus> {
        let status = timeout(STOP_TIMEOUT, self.child.wait()).await.ok()?.ok()?;
        self.exit_status = Some(status.to_string());
        Some(status)
    }

    pub(super) fn try_exit_status(&mut self) -> Result<Option<ExitStatus>> {
        let status = self.child.try_wait().context("checking native CLI exit")?;
        if let Some(status) = status {
            self.exit_status = Some(status.to_string());
        }
        Ok(status)
    }

    /// Lets stderr finish before callers capture diagnostics. Keeps the task owned
    /// while awaiting, so cancellation still lets Drop stop it.
    pub(super) async fn wait_for_stderr(&mut self) -> bool {
        let Some(reader) = self.stderr_reader.as_mut() else {
            return false;
        };
        let result = timeout(STOP_TIMEOUT, &mut *reader).await;
        if result.is_err() {
            reader.abort();
        }
        self.stderr_reader.take();
        matches!(result, Ok(Ok(Ok(()))))
    }

    pub(super) fn stderr_is_empty(&self) -> bool {
        self.stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }
}

impl Drop for ExternalProcess {
    fn drop(&mut self) {
        if !self.cleanup_complete
            && let Err(error) = cleanup::kill_owned(self.child.id(), &self.marker, self.birth)
        {
            tracing::warn!(%error, "native descendant cleanup is incomplete");
        }
        self.stdout_reader.abort();
        if let Some(reader) = &self.stderr_reader {
            reader.abort();
        }
    }
}
