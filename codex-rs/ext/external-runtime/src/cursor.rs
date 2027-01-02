//! Run a persistent Cursor SDK helper in a SEN-owned process group.

use crate::ExternalTurnOutcome;
use crate::InputBlock;
use crate::NativeRunFailed;
use crate::Prompt;
use crate::SteeringReceiver;
use crate::frames::FramePolicy;
use crate::frames::StdoutClosed;
use crate::process::ExternalProcess;
use crate::process::STOP_TIMEOUT;
use crate::process::StderrPolicy;
use crate::process::TurnGuard;
use crate::steering::SteeringInput;
use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use anyhow::ensure;
use serde_json::Value;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const SETUP_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 60);
const FINALIZATION_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 60);
const PREWARM_LIFETIME: Duration = Duration::from_secs(/*secs*/ 300);

/// One helper that has no chat yet. Sharing it bounds memory when many chats are open.
static PREWARMED: Mutex<Option<ExternalProcess>> = Mutex::new(None);

pub struct CursorOptions {
    pub model: String,
    pub effort: Option<String>,
    pub system_instructions: String,
    pub bridge_directory: PathBuf,
    pub store_directory: Option<PathBuf>,
    pub resume: Option<CursorResume>,
}

/// Saved Cursor SDK state that a new helper reopens.
pub enum CursorResume {
    /// The agent's latest checkpoint after a confirmed completed turn.
    Clean {
        agent_id: String,
        checkpoint: String,
    },
    /// The latest persisted state of the owned agent after a failed turn.
    Retry { agent_id: String },
}

/// How an interrupted Cursor transport can replay the prompt after the tool bridge drains.
#[derive(Clone, Copy, Debug)]
pub enum CursorReplay {
    Warm,
    RestartHelper,
}

impl std::fmt::Display for CursorReplay {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Cursor transport failed")
    }
}

impl std::error::Error for CursorReplay {}

pub struct CursorRuntime {
    process: ExternalProcess,
    ready: Ready,
    durable: bool,
    usable: bool,
    finalizing_run: Option<String>,
}

struct Ready {
    id: String,
    model: String,
    effort: Option<String>,
    baseline_effort: Option<String>,
    effort_choices: Vec<String>,
    resumed_without_checkpoint: bool,
}

#[derive(Default)]
struct CursorRun {
    id: Option<String>,
    steer_id: u64,
    steer_pending: bool,
}

impl CursorRuntime {
    #[tracing::instrument(skip_all)]
    pub async fn spawn(options: CursorOptions) -> Result<Self> {
        let api_key = api_key()?;
        let prewarmed = PREWARMED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_if(|process| matches!(process.try_exit_status(), Ok(None)));
        let process = match prewarmed {
            Some(process) => process,
            None => Self::start_helper(&api_key)?,
        };
        Self::initialize(process, options, &api_key).await
    }

    /// Loads the SDK, signs in and lists models before a chat needs them. A later
    /// spawn takes the helper even if it is still loading, or reports any failure itself.
    #[tracing::instrument(skip_all)]
    pub fn prewarm() {
        let Ok(api_key) = api_key() else {
            return;
        };
        let mut slot = PREWARMED.lock().unwrap_or_else(PoisonError::into_inner);
        if slot
            .as_mut()
            .is_some_and(|process| matches!(process.try_exit_status(), Ok(None)))
        {
            return;
        }
        let process = match Self::start_helper(&api_key) {
            Ok(process) => process,
            Err(error) => {
                tracing::debug!(%error, "Cursor SDK helper prewarm failed");
                return;
            }
        };
        let marker = process.marker.clone();
        *slot = Some(process);
        drop(slot);
        tokio::spawn(async move {
            tokio::time::sleep(PREWARM_LIFETIME).await;
            let unused = PREWARMED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take_if(|process| process.marker == marker);
            if let Some(mut process) = unused {
                process.kill().await;
            }
        });
    }

    fn start_helper(api_key: &str) -> Result<ExternalProcess> {
        let mut command = Command::new("node");
        command
            // The helper moves to its chat's private directory during setup.
            .current_dir("/")
            .env("CURSOR_API_KEY", api_key)
            .env_remove("CURSOR_AUTH_TOKEN")
            .env_remove("NODE_OPTIONS")
            .env_remove("NODE_PATH")
            .args([
                "--input-type=module",
                "--eval",
                include_str!("cursor_sdk.mjs"),
            ]);
        if ["https_proxy", "HTTPS_PROXY"]
            .into_iter()
            .filter_map(std::env::var_os)
            .any(|value| !value.is_empty())
        {
            // Let the bridge validate proxy URLs without Node printing them during startup.
            command.env_remove("NODE_USE_ENV_PROXY");
        }
        ExternalProcess::spawn(command, FramePolicy::CursorSdk, StderrPolicy::Discard)
            .context("starting the Cursor SDK helper (requires Node.js)")
    }

    #[tracing::instrument(skip_all)]
    async fn initialize(
        mut process: ExternalProcess,
        options: CursorOptions,
        api_key: &str,
    ) -> Result<Self> {
        let durable = options.store_directory.is_some();
        let initialized = async {
            let resume = options.resume.as_ref();
            let response = request(
                &mut process,
                json!({
                    "type": "init",
                    "model": options.model,
                    "effort": options.effort,
                    "bridgeDirectory": options.bridge_directory,
                    "systemInstructions": options.system_instructions,
                    "storeDirectory": options.store_directory,
                    "resume": resume.map(|resume| match resume {
                        CursorResume::Clean { agent_id, checkpoint } => json!({
                            "kind": "clean",
                            "agentId": agent_id,
                            "checkpoint": checkpoint,
                        }),
                        CursorResume::Retry { agent_id } => json!({
                            "kind": "retry",
                            "agentId": agent_id,
                        }),
                    }),
                }),
            )
            .await?;
            let ready = Ready::parse(&response, options.effort.as_deref())?;
            let resumed_agent_id = resume.map(|resume| match resume {
                CursorResume::Clean { agent_id, .. } | CursorResume::Retry { agent_id } => agent_id,
            });
            if resumed_agent_id.is_some_and(|agent_id| ready.id != *agent_id) {
                process.warnings.push(json!({
                    "type": "sen_warning",
                    "message": "Cursor continued in a different session than the saved one. Earlier context may be missing.",
                }));
            }
            if response["version"]
                .as_str()
                .is_some_and(|version| !version.contains(api_key))
            {
                process.record_cli_version(&response["version"]);
            }
            Ok(ready)
        }
        .await;
        match initialized {
            Ok(ready) => Ok(Self {
                process,
                ready,
                durable,
                usable: true,
                finalizing_run: None,
            }),
            Err(error) => {
                process.kill().await;
                Err(error)
            }
        }
    }

    pub fn validate_prompt(&self, prompt: &Prompt) -> Result<()> {
        prompt_frame(prompt).map(|_| ())
    }

    pub fn resumed_without_checkpoint(&self) -> bool {
        self.ready.resumed_without_checkpoint
    }

    pub fn session_id(&self) -> &str {
        &self.ready.id
    }

    pub fn current_effort(&self) -> Option<&str> {
        self.ready.effort.as_deref()
    }

    pub fn reasoning_efforts(&self) -> impl Iterator<Item = &str> {
        self.ready.effort_choices.iter().map(String::as_str)
    }

    pub fn diagnostic_snapshot(&self) -> Value {
        self.process.diagnostic_snapshot(&None)
    }

    /// Reports whether the helper has exited, for example while the session was idle.
    pub fn has_exited(&mut self) -> Result<bool> {
        let exited = self.process.try_exit_status()?.is_some();
        if exited {
            self.usable = false;
        }
        Ok(exited)
    }

    #[tracing::instrument(skip_all)]
    pub async fn set_effort(&mut self, effort: Option<&str>) -> Result<()> {
        ensure!(self.usable, "Cursor SDK session is no longer usable");
        self.usable = false;
        let mut guard = self.turn_guard();
        let updated: Result<()> = async {
            let response = request(
                &mut self.process,
                json!({"type": "effort", "effort": effort}),
            )
            .await?;
            if response["type"] == "error" && response["code"] == "invalid_effort" {
                return Err(crate::EffortRejected::CursorUnsupported.into());
            }
            let ready = Ready::parse(&response, effort)?;
            ensure!(
                ready.id == self.ready.id
                    && ready.model == self.ready.model
                    && ready.baseline_effort == self.ready.baseline_effort
                    && ready.effort_choices == self.ready.effort_choices
                    && ready.resumed_without_checkpoint == self.ready.resumed_without_checkpoint,
                "Cursor SDK did not confirm the existing session, model, and effort capabilities"
            );
            self.ready = ready;
            Ok(())
        }
        .await;
        match &updated {
            Ok(()) => self.usable = true,
            Err(error) if error.is::<crate::EffortRejected>() => self.usable = true,
            Err(_) => self.process.kill().await,
        }
        guard.armed = false;
        updated
    }

    #[tracing::instrument(skip_all)]
    pub async fn run_turn(
        &mut self,
        prompt: &Prompt,
        events: mpsc::Sender<Value>,
        cancel: CancellationToken,
        mut steering: SteeringReceiver,
        before_write: impl FnOnce() -> Result<()> + Send,
    ) -> Result<ExternalTurnOutcome> {
        ensure!(self.usable, "Cursor SDK session is no longer usable");
        ensure!(
            !cancel.is_cancelled(),
            "Cursor turn cancelled before submission"
        );
        let frame = prompt_frame(prompt)?;
        self.process.send_warnings(&events).await?;
        self.usable = false;
        let mut guard = self.turn_guard();
        let mut run = CursorRun::default();
        let running = async {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("Cursor turn cancelled during submission"),
                result = async {
                    // After this boundary even a failed write may have reached the helper.
                    before_write()?;
                    timeout(SETUP_TIMEOUT, self.process.write_frame(frame)).await
                        .context("Cursor SDK prompt submission timed out")?
                } => result?,
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Ok(None),
                result = read_result(&mut self.process, Some(&events), Some(&mut steering), self.durable, &mut run) => result.map(Some),
            }
        }
        .await;
        let outcome = match running {
            Ok(Some(result)) if result["finalizing"] == true => {
                self.finalizing_run.clone_from(&run.id);
                Ok(turn_outcome(result, /*interrupted*/ false))
            }
            Ok(Some(result)) => {
                self.usable = true;
                Ok(turn_outcome(result, /*interrupted*/ false))
            }
            Ok(None) => {
                let cancelled = timeout(STOP_TIMEOUT, async {
                    self.process.write_frame(json!({"type": "cancel"})).await?;
                    read_result(
                        &mut self.process,
                        Some(&events),
                        /*steering*/ None,
                        self.durable,
                        &mut run,
                    )
                    .await
                })
                .await
                .context("Cursor SDK cancel acknowledgement timed out")
                .and_then(std::convert::identity);
                self.process
                    .terminate()
                    .await
                    .context("Cursor SDK cleanup after cancellation is uncertain")
                    .and(cancelled)
                    .map(|result| turn_outcome(result, /*interrupted*/ true))
            }
            Err(error)
                if !cancel.is_cancelled()
                    && cursor_transport_failed(&error)
                    && error
                        .downcast_ref::<NativeRunFailed>()
                        .is_some_and(|failure| {
                            run.id
                                .as_deref()
                                .is_some_and(|id| failure.result()["uuid"] == id)
                        }) =>
            {
                // The SDK finished the run; the caller must drain its callbacks before replaying.
                self.usable = true;
                Err(error.context(CursorReplay::Warm))
            }
            Err(error) => Err(self.stop_after_failure(error, &cancel).await),
        };
        guard.armed = false;
        if run.steer_pending {
            // A write may have reached Cursor even if its ACK never reached SEN. A
            // reservation still in the steering channel has not started a write.
            let _ = events
                .send(
                    json!({"type": "steer_ack", "runId": run.id, "steerId": run.steer_id,
                    "outcome": "uncertain"}),
                )
                .await;
        }
        outcome
    }

    pub fn is_finalizing(&self) -> bool {
        self.finalizing_run.is_some()
    }

    #[tracing::instrument(skip_all)]
    pub async fn finalize_previous(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<Option<String>> {
        ensure!(self.is_finalizing(), "there is no Cursor turn to finalize");
        let mut run = CursorRun {
            id: self.finalizing_run.clone(),
            ..CursorRun::default()
        };
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Cursor follow-up interrupted before submission"),
            result = timeout(FINALIZATION_TIMEOUT, read_result(&mut self.process, /*events*/ None, /*steering*/ None, self.durable, &mut run)) => result,
        };
        if let Ok(Ok(result)) = result
            && result["status"] == "finished"
        {
            self.finalizing_run = None;
            self.usable = true;
            return Ok(Some(
                result["checkpoint"]
                    .as_str()
                    .context("missing Cursor checkpoint")?
                    .to_owned(),
            ));
        }
        // Closing stdin asks the SDK helper to cancel before forced process cleanup.
        self.process.shutdown().await?;
        Ok(None)
    }

    #[tracing::instrument(skip_all)]
    async fn stop_after_failure(
        &mut self,
        error: anyhow::Error,
        cancel: &CancellationToken,
    ) -> anyhow::Error {
        let closed_by_helper = !cancel.is_cancelled()
            && error
                .chain()
                .any(|cause| cause.is::<StdoutClosed>() || is_broken_pipe(cause));
        let status = if closed_by_helper {
            self.process.wait_for_exit().await
        } else {
            None
        };
        let replay = self.durable && (closed_by_helper || cursor_transport_failed(&error));
        // A failed submission may leave an incomplete line; cancel is not reliable.
        match (status, self.process.terminate().await) {
            (_, Ok(())) if replay && !cancel.is_cancelled() => {
                error.context(CursorReplay::RestartHelper)
            }
            (Some(status), Ok(())) => {
                error.context(format!("Cursor SDK helper exited unexpectedly ({status})"))
            }
            (None, Ok(())) => error,
            (_, Err(cleanup_error)) => {
                tracing::warn!(%cleanup_error, "native descendant cleanup is incomplete");
                error
            }
        }
    }

    #[tracing::instrument(skip_all)]
    pub async fn shutdown(&mut self) -> Result<()> {
        self.usable = false;
        self.process.terminate().await
    }

    fn turn_guard(&self) -> TurnGuard {
        TurnGuard {
            pid: self.process.child.id(),
            armed: true,
            marker: self.process.marker.clone(),
            birth: self.process.birth,
        }
    }
}

fn api_key() -> Result<String> {
    ensure!(
        cfg!(any(target_os = "linux", target_os = "macos")),
        "Cursor runtime currently supports Linux and macOS only"
    );
    std::env::var("CURSOR_API_KEY")
        .ok()
        .filter(|key| !key.trim().is_empty())
        .context("Set CURSOR_API_KEY in the SEN process environment to use Cursor SDK")
}

fn is_broken_pipe(cause: &(dyn std::error::Error + 'static)) -> bool {
    cause
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe)
}

fn cursor_transport_failed(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<NativeRunFailed>()
        .is_some_and(|failure| {
            matches!(
                failure.result()["code"].as_str(),
                Some("network" | "response_stream_closed")
            )
        })
}

impl Ready {
    fn parse(frame: &Value, requested_effort: Option<&str>) -> Result<Self> {
        match frame["type"].as_str() {
            Some("ready") => {}
            Some("error") => return Err(anyhow!(response_error_message(frame))),
            _ => bail!("Cursor SDK did not confirm setup"),
        }
        let id = frame["id"]
            .as_str()
            .filter(|id| !id.is_empty() && !id.starts_with("bc-"))
            .context("Cursor SDK did not return a local session ID")?;
        let model = frame["model"]
            .as_str()
            .filter(|model| !model.is_empty())
            .context("Cursor SDK did not confirm the selected model")?;
        let read_effort = |field| match frame.get(field) {
            Some(Value::Null) => Ok(None),
            Some(Value::String(effort)) if !effort.is_empty() => Ok(Some(effort.as_str())),
            _ => Err(anyhow!("Cursor SDK did not confirm reasoning effort")),
        };
        let effort = read_effort("effort")?;
        let baseline_effort = read_effort("baselineEffort")?;
        let effort_choices: Vec<String> = serde_json::from_value(frame["effortChoices"].clone())
            .context("Cursor SDK did not report reasoning effort choices")?;
        ensure!(
            !effort_choices.iter().any(String::is_empty)
                && [effort, baseline_effort]
                    .into_iter()
                    .flatten()
                    .all(|value| effort_choices.iter().any(|choice| choice == value)),
            "Cursor SDK reported inconsistent reasoning effort choices"
        );
        ensure!(
            effort == requested_effort.or(baseline_effort)
                || (requested_effort == Some("none")
                    && baseline_effort.is_none()
                    && effort.is_none()),
            "Cursor SDK did not confirm the requested reasoning effort"
        );
        Ok(Self {
            id: id.to_owned(),
            model: model.to_owned(),
            effort: effort.map(str::to_owned),
            baseline_effort: baseline_effort.map(str::to_owned),
            effort_choices,
            resumed_without_checkpoint: frame["resumedWithoutCheckpoint"]
                .as_bool()
                .context("Cursor SDK did not confirm whether it resumed with a checkpoint")?,
        })
    }
}

#[tracing::instrument(skip_all)]
async fn request(process: &mut ExternalProcess, request: Value) -> Result<Value> {
    let init = request["type"] == "init";
    let mut phase = if init {
        "starting the helper"
    } else {
        "setting reasoning effort"
    };
    let response: Result<Value> = async {
        timeout(SETUP_TIMEOUT, async {
            // A helper that failed while loading closes stdin after reporting why.
            if let Err(error) = process.write_frame(request).await
                && !error.chain().any(is_broken_pipe)
            {
                return Err(error);
            }
            loop {
                let frame = process
                    .frames
                    .recv()
                    .await
                    .context("Cursor SDK closed during setup")??;
                if !init || frame["type"] != "setup_phase" {
                    return Ok(frame);
                }
                phase = match frame["phase"].as_str() {
                    Some("sdk_import") => "loading the SDK",
                    Some("local_setup") => "opening local session state",
                    Some("model_list") => "listing models",
                    Some("agent_create") => "creating the local agent",
                    Some("agent_resume") => "resuming the local agent",
                    _ => bail!("Unexpected Cursor SDK setup phase"),
                };
            }
        })
        .await
        .context("Cursor SDK setup timed out")?
    }
    .await;
    let response = response.with_context(|| format!("Cursor SDK failed while {phase}"))?;
    if init && response["type"] == "error" {
        bail!(
            "Cursor SDK failed while {phase}: {}",
            response_error_message(&response)
        );
    }
    Ok(response)
}

#[tracing::instrument(skip_all)]
async fn read_result(
    process: &mut ExternalProcess,
    events: Option<&mpsc::Sender<Value>>,
    mut steering: Option<&mut SteeringReceiver>,
    checkpoint_required: bool,
    run: &mut CursorRun,
) -> Result<Value> {
    let foreground = steering.is_some();
    loop {
        let frame = tokio::select! {
            biased;
            frame = process.frames.recv() => frame.context("Cursor SDK stream reader stopped")??,
            Some(SteeringInput::Prompt(Prompt::Text(text))) = async { Some(steering.as_mut()?.recv().await) }, if run.id.is_some() && !run.steer_pending => {
                run.steer_id += 1;
                run.steer_pending = true;
                timeout(SETUP_TIMEOUT, process.write_frame(json!({"type": "steer", "runId": run.id,
                    "steerId": run.steer_id, "text": text})))
                    .await.context("Cursor SDK steer submission timed out")??;
                continue;
            }
        };
        match frame["type"].as_str() {
            Some("run_started") => {
                ensure!(
                    run.id.is_none(),
                    "Cursor SDK started more than one run for a turn"
                );
                let id = frame["runId"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .context("Cursor SDK did not confirm the started run ID")?;
                run.id = Some(id.to_owned());
                continue;
            }
            Some("steer_ack") => {
                if !run.steer_pending
                    || frame["runId"].as_str() != run.id.as_deref()
                    || frame["steerId"].as_u64() != Some(run.steer_id)
                {
                    continue;
                }
                ensure!(
                    matches!(
                        frame["outcome"].as_str(),
                        Some("delivered" | "declined" | "uncertain")
                    ),
                    "Invalid Cursor steer acknowledgement"
                );
                events
                    .context("Cursor SDK steer event consumer missing")?
                    .send(frame)
                    .await
                    .context("Cursor SDK event consumer closed")?;
                run.steer_pending = false;
                continue;
            }
            Some(
                "request_usage"
                | "cursor_context_summary"
                | "connection"
                | "assistant_end"
                | "thinking_end",
            ) => {}
            Some("assistant_delta" | "thinking_delta") if frame["text"].is_string() => {}
            Some("result") => match frame["status"].as_str() {
                Some("finished") => {
                    ensure!(
                        frame["uuid"]
                            .as_str()
                            .is_some_and(|id| run.id.as_deref() == Some(id)),
                        "Cursor SDK did not confirm the completed turn ID"
                    );
                    if frame["finalizing"] == true {
                        if foreground {
                            return Ok(frame);
                        }
                        continue;
                    }
                    ensure!(
                        !checkpoint_required
                            || frame["checkpoint"]
                                .as_str()
                                .is_some_and(|id| !id.is_empty()),
                        "Cursor SDK did not confirm the completed turn checkpoint"
                    );
                    return Ok(frame);
                }
                Some("cancelled") if !foreground => return Ok(frame),
                Some("cancelled") => bail!("Cursor SDK cancelled the turn"),
                Some("error") if foreground => {
                    return Err(NativeRunFailed::new(response_error_message(&frame), frame).into());
                }
                Some("error") => return Err(anyhow!(response_error_message(&frame))),
                _ => bail!("Cursor SDK returned an invalid turn result"),
            },
            Some("error") => return Err(anyhow!(response_error_message(&frame))),
            _ => bail!("Cursor SDK returned an unexpected turn event"),
        }
        // Stop suppresses further text, not accounting or native context changes.
        if let Some(events) = events.filter(|_| {
            foreground
                || matches!(
                    frame["type"].as_str(),
                    Some("request_usage" | "cursor_context_summary")
                )
        }) {
            events
                .send(frame)
                .await
                .context("Cursor SDK event consumer closed")?;
        }
    }
}

fn response_error_message(frame: &Value) -> &'static str {
    match frame["code"].as_str() {
        Some("invalid_effort") => "Cursor SDK does not support the requested reasoning effort",
        Some("invalid_model") => "Cursor SDK does not support the selected model or parameters",
        Some("authentication") => "Cursor SDK authentication failed; check CURSOR_API_KEY",
        Some("sdk_missing") => "The official @cursor/sdk package is not installed for SEN",
        Some("sdk_version") => "The installed @cursor/sdk package is not supported by SEN",
        Some("tool_boundary") => "Cursor SDK could not confirm the SEN tool boundary",
        Some("checkpoint") => "Cursor SDK checkpoint is missing, invalid, or no longer current",
        Some("usage_limit") => "Cursor SDK usage limit reached",
        Some("network") => {
            "Cursor SDK network request failed; check connectivity and any configured proxy"
        }
        Some("response_stream_closed") => {
            "Cursor response stream closed before completion could be confirmed. Resending may repeat any tool actions already taken."
        }
        Some("proxy_config") => "Cursor SDK requires valid HTTP or HTTPS proxy URLs",
        Some("proxy_node") => "Cursor SDK proxy support requires Node.js 24.14+, 25.4+, or newer",
        Some("proxy_http2") => {
            "Cursor SDK requested HTTP/2 in proxy mode; direct fallback is blocked"
        }
        _ => "Cursor SDK returned an unclassified error",
    }
}

fn turn_outcome(result: Value, interrupted: bool) -> ExternalTurnOutcome {
    ExternalTurnOutcome {
        result: Some(result),
        interrupted,
        stopped_for_context_reset: false,
        submitted_steering_count: 0,
        failure: None,
    }
}

fn prompt_frame(prompt: &Prompt) -> Result<Value> {
    let blocks = match prompt {
        Prompt::Text(text) => vec![json!({"type": "text", "text": text})],
        Prompt::Blocks(blocks) => blocks
            .iter()
            .map(|block| match block {
                InputBlock::Text { text } => json!({"type": "text", "text": text}),
                InputBlock::Image { mime_type, data } => {
                    json!({"type": "image", "mimeType": mime_type, "data": data})
                }
            })
            .collect(),
    };
    let frame = json!({"type": "prompt", "blocks": blocks});
    let limit = FramePolicy::CursorSdk.input_limit(&frame);
    ensure!(
        serde_json::to_vec(&frame)?.len() < limit,
        "Cursor input exceeds the SDK frame limit ({limit} bytes); reduce the image or prompt size"
    );
    Ok(frame)
}

#[cfg(all(test, target_os = "linux"))]
#[path = "cursor_tests.rs"]
mod tests;
