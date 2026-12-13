use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use codex_code_mode_protocol::CodeModeOutputTruncation;
use codex_code_mode_protocol::CodeModeToolKind;
use codex_code_mode_protocol::CodeModeToolResult;
use codex_code_mode_protocol::EnabledToolMetadata;
use codex_protocol::ToolName;
use pretty_assertions::assert_eq;

use super::CreateCellRequest;
use super::MAX_IDLE_WORKERS;
use super::PendingRuntimeMode;
use super::RuntimeCommand;
use super::RuntimeCommandSender;
use super::RuntimeControlCommand;
use super::RuntimeControlSender;
use super::RuntimeEvent;
use super::RuntimeWorker;
use super::StoredValues;
use super::TerminateHandle;
use super::WorkerMessage;
use super::WorkerSlot;
use super::register_idle_worker;
use super::spawn_runtime;
use super::wait_until_claimed;
use crate::session_runtime::OutputItem;

#[test]
fn idle_budget_retires_oldest_workers() {
    let mut idle = VecDeque::new();
    let workers: Vec<_> = (0..6)
        .map(|_| {
            let (sender, receiver) = mpsc::channel();
            let worker = Arc::new(WorkerSlot {
                sender,
                gate: Default::default(),
                execution: Default::default(),
                js_started_ms: Default::default(),
            });
            register_idle_worker(&mut idle, &Arc::downgrade(&worker));
            (worker, receiver)
        })
        .collect();

    assert_eq!(idle.len(), MAX_IDLE_WORKERS);
    let cutoff = workers.len() - MAX_IDLE_WORKERS;
    for (worker, receiver) in &workers[..cutoff] {
        assert!(worker.gate.lock().unwrap().retiring);
        assert!(matches!(receiver.try_recv(), Ok(WorkerMessage::Retire)));
    }
    for (worker, receiver) in &workers[cutoff..] {
        assert!(worker.gate.lock().unwrap().is_idle());
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
}

#[test]
fn idle_deadline_retires_the_worker() {
    let (sender, receiver) = mpsc::channel();
    let worker = Arc::new(WorkerSlot {
        sender,
        gate: Default::default(),
        execution: Default::default(),
        js_started_ms: Default::default(),
    });
    let message = wait_until_claimed(&Arc::downgrade(&worker), &receiver, Duration::ZERO, || {
        panic!("idle GC should not delay retirement")
    });

    assert!(message.is_none());
    assert!(worker.gate.lock().unwrap().retiring);
}

struct TestCell {
    commands: RuntimeCommandSender,
    controls: RuntimeControlSender,
    terminate: TerminateHandle,
    events: tokio::sync::mpsc::UnboundedReceiver<RuntimeEvent>,
}

impl TestCell {
    fn start(worker: &RuntimeWorker, source: &str) -> Self {
        let (events, receiver) = tokio::sync::mpsc::unbounded_channel();
        let (commands, controls, terminate) = spawn_runtime(
            worker,
            Default::default(),
            CreateCellRequest {
                tool_call_id: "test".to_string(),
                source: source.to_string(),
                enabled_tools: Arc::new([Arc::new(EnabledToolMetadata {
                    tool_name: ToolName::plain("echo"),
                    global_name: "echo".to_string(),
                    description: String::new(),
                    kind: CodeModeToolKind::Function,
                    signature: None,
                })]),
                tool_preloads: &[],
                output_truncation: CodeModeOutputTruncation::Client,
            },
            events,
            PendingRuntimeMode::PauseUntilResumed,
            /*task_failure_handler*/ None,
        )
        .unwrap();
        Self {
            commands,
            controls,
            terminate,
            events: receiver,
        }
    }

    fn worker(&self) -> Arc<WorkerSlot> {
        Arc::clone(&self.terminate.0.routing.lock().unwrap().worker)
    }

    async fn next(&mut self) -> Option<RuntimeEvent> {
        tokio::time::timeout(Duration::from_secs(5), self.events.recv())
            .await
            .expect("cell event before deadline")
    }

    async fn pending_tool(&mut self) -> String {
        assert!(matches!(self.next().await, Some(RuntimeEvent::Started)));
        let Some(RuntimeEvent::ToolCall { id, .. }) = self.next().await else {
            panic!("expected tool call");
        };
        assert!(matches!(self.next().await, Some(RuntimeEvent::Pending)));
        id
    }

    fn reply(&self, id: String) {
        self.commands
            .send(RuntimeCommand::ToolResponse {
                id,
                result: CodeModeToolResult::from(serde_json::Value::Null),
            })
            .unwrap();
        self.controls.send(RuntimeControlCommand::Resume).unwrap();
    }

    async fn assert_output(&mut self, expected: &[&str]) -> StoredValues {
        let mut output = Vec::new();
        loop {
            match self.next().await.expect("cell must complete") {
                RuntimeEvent::Started => {}
                RuntimeEvent::ContentItem(OutputItem::InputText { text }) => output.push(text),
                RuntimeEvent::Result {
                    stored_value_writes,
                    error_text,
                } => {
                    assert_eq!(error_text, None);
                    assert_eq!(output, expected);
                    return stored_value_writes;
                }
                event => panic!("unexpected event: {event:?}"),
            }
        }
    }
}

#[tokio::test]
async fn parked_tool_cell_shares_an_isolate_without_sharing_its_realm() {
    let worker = RuntimeWorker::default();
    let mut a = TestCell::start(
        &worker,
        r#"
Object.prototype.tag = 7;
store("a", "first");
const tool = tools.echo({});
tool.then(() => Promise.resolve().then(() => text("private microtask")));
await tool;
text(Object.prototype.tag);
text(load("a"));
text(load("b"));
"#,
    );
    let id = a.pending_tool().await;
    let mut b = TestCell::start(
        &worker,
        r#"store("b", "second"); text(Object.prototype.tag); text(load("a"));"#,
    );
    assert!(Arc::ptr_eq(&a.worker(), &b.worker()));
    let writes = b.assert_output(&["undefined", "undefined"]).await;
    assert_eq!(writes.keys().collect::<Vec<_>>(), ["b"]);
    assert!(a.events.try_recv().is_err());

    a.reply(id);
    let writes = a
        .assert_output(&["7", "first", "undefined", "private microtask"])
        .await;
    assert_eq!(writes.keys().collect::<Vec<_>>(), ["a"]);
}

#[tokio::test]
async fn stopping_one_parked_cell_leaves_the_other_parked_cell_intact() {
    let worker = RuntimeWorker::default();
    let mut a = TestCell::start(&worker, r#"await tools.echo({}); text("stopped");"#);
    a.pending_tool().await;
    let mut b = TestCell::start(&worker, r#"await tools.echo({}); text("alive");"#);
    let id = b.pending_tool().await;
    assert!(Arc::ptr_eq(&a.worker(), &b.worker()));

    assert!(a.terminate.terminate_execution());
    assert!(a.next().await.is_none());
    b.reply(id);
    b.assert_output(&["alive"]).await;
}

#[tokio::test]
async fn long_synchronous_turn_does_not_starve_a_queued_cell() {
    let worker = RuntimeWorker::default();
    let mut a = TestCell::start(&worker, r#"while (true) {}"#);
    // Queue immediately, including before A has entered JavaScript. The
    // pending start needs the same protection as a cell submitted after 2 ms.
    let mut b = TestCell::start(&worker, r#"text("overflow");"#);
    assert!(matches!(a.next().await, Some(RuntimeEvent::Started)));
    b.assert_output(&["overflow"]).await;
    assert!(!Arc::ptr_eq(&a.worker(), &b.worker()));
    assert!(a.terminate.terminate_execution());
    assert!(a.next().await.is_none());
}
