#![cfg(test)]

use super::process::OutputDrainPolicy;
use super::process::UnifiedExecProcess;
use crate::unified_exec::UnifiedExecError;
use codex_exec_server::ExecProcess;
use codex_exec_server::ExecProcessEventReceiver;
use codex_exec_server::ExecProcessFuture;
use codex_exec_server::ExecServerError;
use codex_exec_server::ProcessId;
use codex_exec_server::ProcessSignal;
use codex_exec_server::ReadResponse;
use codex_exec_server::StartedExecProcess;
use codex_exec_server::WriteResponse;
use codex_exec_server::WriteStatus;
use pretty_assertions::assert_eq;
use std::collections::VecDeque;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::sync::mpsc;
use tokio::sync::watch;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Cleanup {
    Terminate,
    AbandonStart,
}

struct MockExecProcess {
    process_id: ProcessId,
    write_response: WriteResponse,
    read_responses: Mutex<VecDeque<ReadResponse>>,
    terminate_error: Option<String>,
    wake_tx: watch::Sender<u64>,
    cleanup: mpsc::UnboundedSender<Cleanup>,
}

impl MockExecProcess {
    async fn read(&self) -> Result<ReadResponse, ExecServerError> {
        Ok(self
            .read_responses
            .lock()
            .await
            .pop_front()
            .unwrap_or(ReadResponse {
                chunks: Vec::new(),
                next_seq: 1,
                exited: false,
                exit_code: None,
                closed: false,
                failure: None,
                sandbox_denied: false,
            }))
    }

    async fn terminate(&self) -> Result<(), ExecServerError> {
        let _ = self.cleanup.send(Cleanup::Terminate);
        if let Some(message) = &self.terminate_error {
            return Err(ExecServerError::Protocol(message.clone()));
        }
        Ok(())
    }
}

impl ExecProcess for MockExecProcess {
    fn process_id(&self) -> &ProcessId {
        &self.process_id
    }

    fn subscribe_wake(&self) -> watch::Receiver<u64> {
        self.wake_tx.subscribe()
    }

    fn subscribe_events(&self) -> ExecProcessEventReceiver {
        ExecProcessEventReceiver::empty()
    }

    fn read(
        &self,
        _after_seq: Option<u64>,
        _max_bytes: Option<usize>,
        _wait_ms: Option<u64>,
    ) -> ExecProcessFuture<'_, ReadResponse> {
        Box::pin(MockExecProcess::read(self))
    }

    fn write(&self, _chunk: Vec<u8>) -> ExecProcessFuture<'_, WriteResponse> {
        Box::pin(async { Ok(self.write_response.clone()) })
    }

    fn signal(&self, _signal: ProcessSignal) -> ExecProcessFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn terminate(&self) -> ExecProcessFuture<'_, ()> {
        Box::pin(MockExecProcess::terminate(self))
    }

    fn abandon_start(self: Arc<Self>) {
        let _ = self.cleanup.send(Cleanup::AbandonStart);
    }
}

fn remote_start(
    write_status: WriteStatus,
    terminate_error: Option<String>,
    sandbox_type: impl Into<Option<codex_protocol::sandbox::SandboxType>>,
) -> (StartedExecProcess, mpsc::UnboundedReceiver<Cleanup>) {
    let (wake_tx, _wake_rx) = watch::channel(0);
    let (cleanup, observed) = mpsc::unbounded_channel();
    let started = StartedExecProcess {
        process: Arc::new(MockExecProcess {
            process_id: "test-process".to_string().into(),
            write_response: WriteResponse {
                status: write_status,
            },
            read_responses: Mutex::new(VecDeque::new()),
            terminate_error,
            wake_tx,
            cleanup,
        }),
        sandbox_type: sandbox_type.into(),
    };

    (started, observed)
}

pub(super) async fn remote_process(
    write_status: WriteStatus,
    terminate_error: Option<String>,
    sandbox_type: impl Into<Option<codex_protocol::sandbox::SandboxType>>,
) -> UnifiedExecProcess {
    remote_process_with_cleanup(write_status, terminate_error, sandbox_type)
        .await
        .0
}

pub(super) async fn remote_process_with_cleanup(
    write_status: WriteStatus,
    terminate_error: Option<String>,
    sandbox_type: impl Into<Option<codex_protocol::sandbox::SandboxType>>,
) -> (UnifiedExecProcess, mpsc::UnboundedReceiver<Cleanup>) {
    let (started, observed) = remote_start(write_status, terminate_error, sandbox_type);
    let process = UnifiedExecProcess::from_exec_server_started(
        started,
        OutputDrainPolicy::WaitForOutputClosure,
    );
    (process, observed)
}

#[tokio::test]
async fn dropping_unpublished_remote_start_abandons_it_once() {
    let (started, mut observed) = remote_start(
        WriteStatus::Accepted,
        /*terminate_error*/ None,
        /*sandbox_type*/ None,
    );
    let process = UnifiedExecProcess::from_exec_server_started(
        started,
        OutputDrainPolicy::WaitForOutputClosure,
    );
    drop(process);

    assert_eq!(observed.recv().await, Some(Cleanup::AbandonStart));
    assert_eq!(observed.recv().await, None);
}

#[tokio::test(start_paused = true)]
async fn dropping_explicitly_abandoned_remote_start_does_not_clean_up_twice() {
    let (process, mut observed) = remote_process_with_cleanup(
        WriteStatus::Accepted,
        /*terminate_error*/ None,
        /*sandbox_type*/ None,
    )
    .await;
    process.abandon_start();
    assert_eq!(observed.try_recv(), Ok(Cleanup::AbandonStart));

    drop(process);
    assert_eq!(observed.recv().await, None);
}

#[tokio::test]
async fn remote_write_unknown_process_marks_process_exited() {
    let process = remote_process(
        WriteStatus::UnknownProcess,
        /*terminate_error*/ None,
        codex_protocol::sandbox::SandboxType::None,
    )
    .await;

    let err = process
        .write(b"hello")
        .await
        .expect_err("expected write failure");

    assert!(matches!(err, UnifiedExecError::WriteToStdin));
    assert!(process.has_exited());
}

#[tokio::test]
async fn remote_write_closed_stdin_marks_process_exited() {
    let process = remote_process(
        WriteStatus::StdinClosed,
        /*terminate_error*/ None,
        codex_protocol::sandbox::SandboxType::None,
    )
    .await;

    let err = process
        .write(b"hello")
        .await
        .expect_err("expected write failure");

    assert!(matches!(err, UnifiedExecError::WriteToStdin));
    assert!(process.has_exited());
}

#[tokio::test]
async fn fail_and_terminate_preserves_failure_message() {
    let process = remote_process(
        WriteStatus::StdinClosed,
        /*terminate_error*/ None,
        codex_protocol::sandbox::SandboxType::None,
    )
    .await;

    process.fail_and_terminate("network denied".to_string());
    assert!(matches!(
        process.write(b"hello").await,
        Err(UnifiedExecError::WriteToStdin)
    ));
    process
        .terminate_confirmed()
        .await
        .expect("terminate should succeed");
    process.fail_and_terminate("second failure".to_string());

    assert_eq!(
        (
            process.has_exited(),
            process.exit_code(),
            process.failure_message()
        ),
        (true, None, Some("network denied".to_string()))
    );
}

#[test_case::test_case(WriteStatus::UnknownProcess, 7; "unknown_process")]
#[test_case::test_case(WriteStatus::StdinClosed, 7; "closed_stdin")]
#[test_case::test_case(WriteStatus::StdinClosed, 0; "explicit_denial_with_zero_exit_code")]
#[tokio::test(start_paused = true)]
async fn remote_lifecycle_updates_preserve_recovered_exit_state(
    write_status: WriteStatus,
    exit_code: i32,
) {
    let (wake_tx, _wake_rx) = watch::channel(0);
    let process = UnifiedExecProcess::from_exec_server_started(
        StartedExecProcess {
            process: Arc::new(MockExecProcess {
                process_id: "test-process".to_string().into(),
                write_response: WriteResponse {
                    status: write_status,
                },
                read_responses: Mutex::new(VecDeque::from([ReadResponse {
                    chunks: Vec::new(),
                    next_seq: 1,
                    exited: true,
                    exit_code: Some(exit_code),
                    closed: true,
                    failure: None,
                    sandbox_denied: true,
                }])),
                terminate_error: None,
                wake_tx,
                cleanup: mpsc::unbounded_channel().0,
            }),
            sandbox_type: Some(codex_protocol::sandbox::SandboxType::None),
        },
        OutputDrainPolicy::WaitForOutputClosure,
    );

    // A rejected write first reports exit without a status. The final read then
    // recovers the executor's actual exit code and sandbox-denial classification.
    process.output_handles().collection_finished.cancel();
    assert!(matches!(
        process.write(b"hello").await,
        Err(UnifiedExecError::WriteToStdin)
    ));
    process.output_handles().output_closed.cancelled().await;

    assert!(matches!(
        process.write(b"hello").await,
        Err(UnifiedExecError::WriteToStdin)
    ));
    process.fail_and_terminate("network denied".to_string());
    process
        .terminate_confirmed()
        .await
        .expect("terminate should succeed");

    assert_eq!(
        (
            process.has_exited(),
            process.exit_code(),
            process.failure_message()
        ),
        (true, Some(exit_code), Some("network denied".to_string()))
    );
    assert!(matches!(
        process
            .check_for_sandbox_denial_with_text("unrelated output")
            .await,
        Err(UnifiedExecError::SandboxDenied { .. })
    ));
}

#[tokio::test]
async fn remote_terminate_confirmed_updates_state_on_success_only() {
    let process = remote_process(
        WriteStatus::Accepted,
        Some("terminate unavailable".to_string()),
        codex_protocol::sandbox::SandboxType::None,
    )
    .await;

    let err = process
        .terminate_confirmed()
        .await
        .expect_err("expected terminate failure");

    assert!(matches!(err, UnifiedExecError::ProcessFailed { .. }));
    assert!(!process.has_exited());

    let process = remote_process(
        WriteStatus::Accepted,
        /*terminate_error*/ None,
        codex_protocol::sandbox::SandboxType::None,
    )
    .await;

    process
        .terminate_confirmed()
        .await
        .expect("terminate should succeed");

    assert!(process.has_exited());
}

#[tokio::test]
async fn remote_process_preserves_executor_sandbox_type() {
    use codex_protocol::sandbox::SandboxType;
    for sandbox_type in [
        None,
        Some(SandboxType::None),
        Some(SandboxType::LinuxSeccomp),
    ] {
        let process = remote_process(
            WriteStatus::Accepted,
            /*terminate_error*/ None,
            sandbox_type,
        )
        .await;
        assert_eq!(process.sandbox_type(), sandbox_type);
    }
}
