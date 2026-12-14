mod audio;
mod callbacks;
mod event_channel;
mod globals;
mod json_equality;
mod mcp_result;
mod module_loader;
mod timers;
mod value;
mod worker;

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::mpsc as std_mpsc;

use crate::session_runtime::OutputItem;
use crate::session_runtime::StoredValues;
use crate::session_runtime::ToolCatalog;
use codex_code_mode_protocol::CodeModeToolKind;
use codex_code_mode_protocol::CodeModeToolResult;
use codex_protocol::ToolName;
pub(crate) use event_channel::RuntimeEventReceiver;
pub(crate) use event_channel::RuntimeEventSender;
pub(crate) use event_channel::runtime_event_channel;
use serde_json::Value as JsonValue;
pub(crate) use worker::RuntimeWorker;
pub(crate) use worker::TerminateHandle;
use worker::Termination;
pub(crate) use worker::recent_large_result;
pub(crate) use worker::spawn_runtime;

#[derive(Debug)]
pub(crate) enum RuntimeCommand {
    ToolResponse {
        id: String,
        result: CodeModeToolResult,
    },
    ToolError {
        id: String,
        error_text: String,
    },
    TimeoutFired {
        id: u64,
    },
    ObservePendingFrontier,
    Terminate,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PendingRuntimeMode {
    #[cfg(test)]
    Continue,
    PauseUntilResumed,
}

#[derive(Debug)]
pub(crate) enum RuntimeControlCommand {
    Continue,
    Resume,
    Terminate,
}

#[derive(Debug)]
pub(crate) enum RuntimeEvent {
    Started,
    Pending,
    ContentItem(OutputItem),
    YieldRequested,
    ToolCall {
        id: String,
        name: ToolName,
        kind: CodeModeToolKind,
        input: ToolInput,
    },
    Notify {
        call_id: String,
        text: String,
    },
    Result {
        stored_value_writes: StoredValues,
        error_text: Option<String>,
    },
    ThreadPanicked,
}

#[derive(Debug)]
pub(crate) enum ToolInput {
    Decoded(Option<JsonValue>),
    Encoded(String),
}

pub(super) struct RuntimeState {
    event_tx: RuntimeEventSender,
    pending_tool_calls: HashMap<String, v8::Global<v8::PromiseResolver>>,
    pending_timeouts: HashMap<u64, timers::ScheduledTimeout>,
    stored_values: StoredValues,
    stored_value_writes: StoredValues,
    enabled_tools: ToolCatalog,
    next_tool_call_id: u64,
    next_timeout_id: u64,
    tool_call_id: String,
    runtime_command_tx: std_mpsc::Sender<RuntimeCommand>,
    exit_requested: bool,
    external_bytes: usize,
}

pub(super) enum CompletionState {
    Pending,
    Completed { error_text: Option<String> },
}

fn run_runtime(
    scope: &mut v8::PinScope<'_, '_>,
    source: &str,
    event_tx: &RuntimeEventSender,
    command_rx: &std_mpsc::Receiver<RuntimeCommand>,
    control_rx: &std_mpsc::Receiver<RuntimeControlCommand>,
    pending_mode: PendingRuntimeMode,
    termination: &Mutex<Termination>,
) -> Option<Option<String>> {
    let pending_promise = match module_loader::evaluate_main_module(scope, source) {
        Ok(pending_promise) => pending_promise,
        Err(error_text) => {
            return Some(Some(error_text));
        }
    };

    match module_loader::completion_state(scope, pending_promise.as_ref()) {
        CompletionState::Completed { error_text } => {
            return Some(error_text);
        }
        CompletionState::Pending => {}
    }

    let mut pending_promise = pending_promise;
    loop {
        {
            let mut state = termination.lock().unwrap();
            if !matches!(*state, Termination::InJs(_)) {
                break;
            }
            *state = Termination::Parked;
        }
        let Some(command) = next_runtime_command(event_tx, command_rx, control_rx, pending_mode)
        else {
            break;
        };
        if matches!(command, RuntimeCommand::Terminate) {
            break;
        }
        {
            let mut state = termination.lock().unwrap();
            if !matches!(*state, Termination::Parked) {
                break;
            }
            *state = Termination::InJs(scope.thread_safe_handle());
        }
        match command {
            RuntimeCommand::Terminate => unreachable!(),
            RuntimeCommand::ToolResponse { id, result } => {
                if let Err(error_text) =
                    module_loader::resolve_tool_response(scope, &id, Ok(result))
                {
                    return Some(Some(error_text));
                }
            }
            RuntimeCommand::ToolError { id, error_text } => {
                if let Err(runtime_error) =
                    module_loader::resolve_tool_response(scope, &id, Err(error_text))
                {
                    return Some(Some(runtime_error));
                }
            }
            RuntimeCommand::TimeoutFired { id } => {
                if let Err(runtime_error) = timers::invoke_timeout_callback(scope, id) {
                    return Some(Some(runtime_error));
                }
            }
            RuntimeCommand::ObservePendingFrontier => {}
        }

        match module_loader::completion_state(scope, pending_promise.as_ref()) {
            CompletionState::Completed { error_text } => {
                return Some(error_text);
            }
            CompletionState::Pending => {}
        }

        if let Some(promise) = pending_promise.as_ref() {
            let promise = v8::Local::new(scope, promise);
            if promise.state() != v8::PromiseState::Pending {
                pending_promise = None;
            }
        }
    }
    None
}

fn next_runtime_command(
    event_tx: &RuntimeEventSender,
    command_rx: &std_mpsc::Receiver<RuntimeCommand>,
    control_rx: &std_mpsc::Receiver<RuntimeControlCommand>,
    pending_mode: PendingRuntimeMode,
) -> Option<RuntimeCommand> {
    loop {
        match command_rx.try_recv() {
            Ok(command) => return Some(command),
            Err(std_mpsc::TryRecvError::Disconnected) => return None,
            Err(std_mpsc::TryRecvError::Empty) => {}
        }

        let _ = event_tx.blocking_send(RuntimeEvent::Pending);
        match pending_mode {
            #[cfg(test)]
            PendingRuntimeMode::Continue => return command_rx.recv().ok(),
            PendingRuntimeMode::PauseUntilResumed => match control_rx.recv().ok()? {
                RuntimeControlCommand::Continue => return command_rx.recv().ok(),
                RuntimeControlCommand::Resume => continue,
                RuntimeControlCommand::Terminate => return Some(RuntimeCommand::Terminate),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use pretty_assertions::assert_eq;
    use tokio::sync::mpsc;

    use super::PendingRuntimeMode;
    use super::RuntimeCommand;
    use super::RuntimeControlCommand;
    use super::RuntimeEvent;
    use super::RuntimeWorker;
    use super::spawn_runtime;
    use super::worker::supervise_runtime;
    use crate::session_runtime::CreateCellRequest;
    use crate::session_runtime::OutputItem;

    fn execute_request(source: &str) -> CreateCellRequest {
        CreateCellRequest {
            tool_call_id: "call_1".to_string(),
            enabled_tools: Default::default(),
            tool_preloads: &[],
            source: source.to_string(),
            output_truncation: codex_code_mode_protocol::CodeModeOutputTruncation::Client,
        }
    }

    #[test]
    fn linked_v8_has_sandbox_enabled() {
        unsafe extern "C" {
            fn v8__V8__IsSandboxEnabled() -> bool;
        }

        // `rusty_v8` exposes this symbol for verifying linked sandbox support.
        assert!(
            unsafe { v8__V8__IsSandboxEnabled() },
            "code mode must link against sandbox-enabled V8"
        );
    }

    #[tokio::test]
    async fn runtime_thread_panic_before_initialization_is_reported_directly() {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        drop(event_rx);
        let (failure_tx, mut failure_rx) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            supervise_runtime(
                &event_tx.into(),
                Some(std::sync::Arc::new(move |reason| {
                    let _ = failure_tx.send(reason);
                })),
                || panic!("runtime thread panic probe"),
            )
        });

        assert_eq!(
            failure_rx.recv().await.expect("runtime failure"),
            "code-mode V8 runtime thread panicked"
        );
    }

    #[tokio::test]
    async fn runtime_thread_panic_is_forwarded_without_owner_supervision() {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            supervise_runtime(&event_tx.into(), /*task_failure_handler*/ None, || {
                panic!("runtime thread panic probe")
            })
        });

        assert!(matches!(
            event_rx.recv().await,
            Some(RuntimeEvent::ThreadPanicked)
        ));
    }

    #[tokio::test]
    async fn terminate_execution_stops_javascript() {
        for source in [
            r#"notify("started"); while (true) {}"#,
            // The failed first read enters JSON fallback, whose TryCatch must preserve termination.
            r#"
let reads = 0;
const value = {
    get image_url() {
        if (++reads === 1) throw new Error("enter fallback");
        notify("started");
        while (true) {}
    }
};
try { image(value); } catch {}
text("continued after cancellation");
"#,
        ] {
            let (event_tx, mut event_rx) = mpsc::unbounded_channel();
            let (_runtime_tx, _runtime_control_tx, runtime_terminate_handle) = spawn_runtime(
                &RuntimeWorker::default(),
                HashMap::new(),
                execute_request(source),
                event_tx,
                PendingRuntimeMode::Continue,
                /*task_failure_handler*/ None,
            )
            .unwrap();

            let started_event = tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(started_event, RuntimeEvent::Started));

            // Started precedes evaluation; the notification proves the workload is running.
            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
                    .await
                    .unwrap(),
                Some(RuntimeEvent::Notify { .. })
            ));
            assert!(runtime_terminate_handle.terminate_execution());

            let result_event = tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let RuntimeEvent::Result { error_text, .. } = result_event else {
                panic!("expected runtime result after termination");
            };
            assert!(error_text.is_some());

            assert!(
                tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn pending_mode_freezes_runtime_commands_until_resume() {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let (runtime_tx, runtime_control_tx, _runtime_terminate_handle) = spawn_runtime(
            &RuntimeWorker::default(),
            HashMap::new(),
            execute_request(
                r#"
await new Promise((resolve) => setTimeout(resolve, 60_000));
text("after");
await new Promise(() => {});
"#,
            ),
            event_tx,
            PendingRuntimeMode::PauseUntilResumed,
            /*task_failure_handler*/ None,
        )
        .unwrap();

        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
                .await
                .unwrap()
                .unwrap(),
            RuntimeEvent::Started
        ));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
                .await
                .unwrap()
                .unwrap(),
            RuntimeEvent::Pending
        ));

        runtime_tx
            .send(RuntimeCommand::TimeoutFired { id: 1 })
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
                .await
                .is_err()
        );

        runtime_control_tx
            .send(RuntimeControlCommand::Resume)
            .unwrap();

        let content_event = tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let RuntimeEvent::ContentItem(OutputItem::InputText { text }) = content_event else {
            panic!("expected resumed runtime output");
        };
        assert_eq!(text, "after");
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
                .await
                .unwrap()
                .unwrap(),
            RuntimeEvent::Pending
        ));

        runtime_control_tx
            .send(RuntimeControlCommand::Terminate)
            .unwrap();
    }

    #[tokio::test]
    async fn timers_release_tasks_when_cleared_or_the_cell_finishes() {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let (_runtime_tx, _runtime_control_tx, _runtime_terminate_handle) = spawn_runtime(
            &RuntimeWorker::default(),
            HashMap::new(),
            execute_request(
                r#"
clearTimeout(setTimeout(() => text("cancelled"), 3_600_000));
await new Promise((resolve) => setTimeout(resolve, 3_600_000));
text("done");
setTimeout(() => text("late"), 3_600_000);
"#,
            ),
            event_tx,
            PendingRuntimeMode::Continue,
            /*task_failure_handler*/ None,
        )
        .unwrap();

        loop {
            match tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
                .await
                .unwrap()
            {
                Some(RuntimeEvent::Pending) => break,
                Some(_) => {}
                None => panic!("runtime closed before the timer was pending"),
            }
        }
        tokio::task::yield_now().await;
        assert_eq!(
            tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks(),
            1
        );
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(3_600)).await;
        tokio::time::resume();

        let mut output = Vec::new();
        while let Some(event) = tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
            .await
            .expect("timer runtime should finish")
        {
            match event {
                RuntimeEvent::ContentItem(item) => output.push(item),
                RuntimeEvent::Result { error_text, .. } => assert_eq!(error_text, None),
                _ => {}
            }
        }
        assert_eq!(
            output,
            vec![OutputItem::InputText {
                text: "done".to_string()
            }]
        );
        tokio::task::yield_now().await;
        assert_eq!(
            tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks(),
            0
        );
    }
}
