use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::apply_patch::convert_apply_patch_to_protocol;
use crate::environment_selection::ResolveEnvError;
use crate::function_tool::FunctionCallError;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::context::ApplyPatchToolOutput;
use crate::tools::context::SharedTurnDiffTracker;
use crate::tools::context::ToolCtx;
use crate::tools::context::ToolEnvironments;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::events::ToolEmitter;
use crate::tools::events::ToolEventCtx;
use crate::tools::handlers::apply_patch_spec::create_apply_patch_freeform_tool;
use crate::tools::handlers::selected_executor;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolArgumentDiffConsumer;
use crate::tools::registry::ToolExecutor;
use crate::tools::runtimes::apply_patch::ApplyPatchRequest;
use crate::tools::runtimes::apply_patch::apply_patch;
use codex_apply_patch::ApplyPatchArgs;
use codex_apply_patch::Hunk;
use codex_apply_patch::StreamingPatchParser;
use codex_async_utils::OrCancelExt;
use codex_features::Feature;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::FileChange;
use codex_protocol::protocol::PatchApplyUpdatedEvent;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use codex_utils_path_uri::PathUri;
use codex_utils_path_uri::RegisteredPath;

const APPLY_PATCH_ARGUMENT_DIFF_BUFFER_INTERVAL: Duration = Duration::from_millis(500);

/// Handles freeform `apply_patch` requests and routes verified patches to the
/// selected environment filesystem.
#[derive(Default)]
pub struct ApplyPatchHandler {
    multi_environment: bool,
}

impl ApplyPatchHandler {
    pub(crate) fn new(multi_environment: bool) -> Self {
        Self { multi_environment }
    }
}

#[derive(Default)]
struct ApplyPatchArgumentDiffConsumer {
    parser: StreamingPatchParser,
    last_sent_at: Option<Instant>,
    pending: Option<PatchApplyUpdatedEvent>,
}

impl ToolArgumentDiffConsumer for ApplyPatchArgumentDiffConsumer {
    fn consume_diff(
        &mut self,
        step: &StepContext,
        call_id: String,
        diff: &str,
    ) -> Option<EventMsg> {
        if !step
            .turn
            .config
            .features
            .enabled(Feature::ApplyPatchStreamingEvents)
        {
            return None;
        }

        self.push_delta(step, call_id, diff)
            .map(EventMsg::PatchApplyUpdated)
    }

    fn finish(&mut self) -> Result<Option<EventMsg>, FunctionCallError> {
        self.finish_update_on_complete()
            .map(|event| event.map(EventMsg::PatchApplyUpdated))
    }
}

impl ApplyPatchArgumentDiffConsumer {
    fn push_delta(
        &mut self,
        step: &StepContext,
        call_id: String,
        delta: &str,
    ) -> Option<PatchApplyUpdatedEvent> {
        let hunks = self.parser.push_delta(delta).ok()?;
        if hunks.is_empty() {
            return None;
        }
        let changes = convert_apply_patch_hunks_to_protocol(&hunks);
        let environment_cwd =
            step.resolve_env(self.parser.environment_id())
                .ok()
                .map(|environment| {
                    RegisteredPath::new(
                        environment.selection.environment_id.clone(),
                        environment.cwd().clone(),
                    )
                });
        let event = PatchApplyUpdatedEvent {
            environment_cwd,
            call_id,
            changes,
        };
        let now = Instant::now();
        match self.last_sent_at {
            Some(last_sent_at)
                if now.duration_since(last_sent_at) < APPLY_PATCH_ARGUMENT_DIFF_BUFFER_INTERVAL =>
            {
                self.pending = Some(event);
                None
            }
            Some(_) | None => {
                self.pending = None;
                self.last_sent_at = Some(now);
                Some(event)
            }
        }
    }

    fn finish_update_on_complete(
        &mut self,
    ) -> Result<Option<PatchApplyUpdatedEvent>, FunctionCallError> {
        self.parser.finish().map_err(|err| {
            FunctionCallError::RespondToModel(format!("failed to parse apply_patch: {err}"))
        })?;

        let event = self.pending.take();
        if event.is_some() {
            self.last_sent_at = Some(Instant::now());
        }
        Ok(event)
    }
}

fn convert_apply_patch_hunks_to_protocol(hunks: &[Hunk]) -> HashMap<String, FileChange> {
    hunks
        .iter()
        .map(|hunk| {
            let path = hunk_source_path(hunk).to_string_lossy().into_owned();
            let change = match hunk {
                Hunk::AddFile { contents, .. } => FileChange::Add {
                    content: contents.clone(),
                },
                Hunk::DeleteFile { .. } => FileChange::Delete {
                    content: String::new(),
                },
                Hunk::UpdateFile {
                    chunks, move_path, ..
                } => FileChange::Update {
                    unified_diff: format_update_chunks_for_progress(chunks),
                    move_path: move_path.clone(),
                },
            };
            (path, change)
        })
        .collect()
}

fn hunk_source_path(hunk: &Hunk) -> &Path {
    match hunk {
        Hunk::AddFile { path, .. } | Hunk::DeleteFile { path } | Hunk::UpdateFile { path, .. } => {
            path
        }
    }
}

fn format_update_chunks_for_progress(chunks: &[codex_apply_patch::UpdateFileChunk]) -> String {
    let mut unified_diff = String::new();
    for chunk in chunks {
        match &chunk.change_context {
            Some(context) => {
                unified_diff.push_str("@@ ");
                unified_diff.push_str(context);
                unified_diff.push('\n');
            }
            None => {
                unified_diff.push_str("@@");
                unified_diff.push('\n');
            }
        }
        for line in &chunk.old_lines {
            unified_diff.push('-');
            unified_diff.push_str(line);
            unified_diff.push('\n');
        }
        for line in &chunk.new_lines {
            unified_diff.push('+');
            unified_diff.push_str(line);
            unified_diff.push('\n');
        }
        if chunk.is_end_of_file {
            unified_diff.push_str("*** End of File");
            unified_diff.push('\n');
        }
    }
    unified_diff
}

impl ToolExecutor<ToolInvocation> for ApplyPatchHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("apply_patch")
    }

    fn spec(&self) -> ToolSpec {
        create_apply_patch_freeform_tool(self.multi_environment)
    }

    fn handle(&self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'_> {
        Box::pin(self.handle_call(invocation))
    }
}

impl ApplyPatchHandler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let ToolInvocation {
            environments,
            session,
            step_context,
            cancellation_token,
            tracker,
            call_id,
            tool_name,
            payload,
            ..
        } = invocation;

        let ToolPayload::Custom { input: patch_input } = payload else {
            return Err(FunctionCallError::RespondToModel(
                "apply_patch handler received unsupported payload".to_string(),
            ));
        };
        let turn_environment = selected_executor(&environments, &step_context)?;
        let request = prepare_patch_request(&patch_input, turn_environment).await?;
        let tool_ctx = ToolCtx {
            session,
            step_context,
            cancellation_token,
            call_id: call_id.into(),
            tool_name,
        };
        let content = execute_prepared_patch(&request, Some(&tracker), tool_ctx).await?;
        Ok(boxed_tool_output(ApplyPatchToolOutput::from_text(content)))
    }
}

impl CoreToolRuntime for ApplyPatchHandler {
    fn environments_for_input(
        &self,
        invocation: &ToolInvocation,
    ) -> Result<ToolEnvironments, FunctionCallError> {
        let ToolPayload::Custom { input } = &invocation.payload else {
            return Err(FunctionCallError::Fatal(
                "expected apply_patch input".to_string(),
            ));
        };
        let args = codex_apply_patch::parse_patch(input).map_err(|err| {
            FunctionCallError::RespondToModel(format!("apply_patch verification failed: {err}"))
        })?;
        let environment = invocation
            .step_context
            .resolve_env(args.environment_id.as_deref())
            .map_err(|err| match err {
                ResolveEnvError::TargetRequired => FunctionCallError::RespondToModel(
                    "Multiple environments are attached. Add `*** Environment ID: <id>` on its own line immediately after `*** Begin Patch` with an ID from `<environment_context>`.".to_string(),
                ),
                err => err.into(),
            })?;
        Ok(ToolEnvironments::single_executor(environment))
    }

    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Custom { .. })
    }

    fn create_diff_consumer(&self) -> Option<Box<dyn ToolArgumentDiffConsumer>> {
        Some(Box::<ApplyPatchArgumentDiffConsumer>::default())
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn intercept_apply_patch(
    command: &[String],
    cwd: &PathUri,
    turn_environment: &TurnEnvironment,
    session: Arc<Session>,
    step_context: Arc<StepContext>,
    cancellation_token: CancellationToken,
    tracker: Option<&SharedTurnDiffTracker>,
    call_id: &str,
    tool_name: &str,
) -> Result<Option<String>, FunctionCallError> {
    let tool_ctx = ToolCtx {
        session,
        step_context,
        cancellation_token,
        call_id: call_id.to_string(),
        tool_name: ToolName::plain(tool_name),
    };
    let Some(prepared) = prepare_intercepted_patch(command, cwd, turn_environment, &tool_ctx)
        .await
        .map_err(|error| match error {
            FunctionCallError::RespondToModel(message) => {
                FunctionCallError::FailedBeforeExecution(message)
            }
            error => error,
        })?
    else {
        return Ok(None);
    };
    if tool_ctx.cancellation_token.is_cancelled() {
        return Err(FunctionCallError::Blocked(
            "tool call cancelled".to_string(),
        ));
    }
    execute_prepared_patch(&prepared, tracker, tool_ctx)
        .await
        .map(Some)
}

fn patch_verification_error(error: impl std::fmt::Display) -> FunctionCallError {
    FunctionCallError::RespondToModel(format!("apply_patch verification failed: {error}"))
}

async fn prepare_intercepted_patch(
    command: &[String],
    cwd: &PathUri,
    turn_environment: &TurnEnvironment,
    tool_ctx: &ToolCtx,
) -> Result<Option<ApplyPatchRequest>, FunctionCallError> {
    let (args, workdir) = match codex_apply_patch::maybe_parse_apply_patch(command, cwd) {
        codex_apply_patch::MaybeApplyPatch::Body { args, workdir } => (args, workdir),
        codex_apply_patch::MaybeApplyPatch::ImplicitInvocation => {
            return Err(patch_verification_error(
                codex_apply_patch::ApplyPatchError::ImplicitInvocation,
            ));
        }
        codex_apply_patch::MaybeApplyPatch::PatchParseError(error) => {
            return Err(patch_verification_error(error));
        }
        codex_apply_patch::MaybeApplyPatch::ShellParseError(error) => {
            tracing::trace!("Failed to parse apply_patch input, {error:?}");
            return Ok(None);
        }
        codex_apply_patch::MaybeApplyPatch::NotApplyPatch => return Ok(None),
    };
    if let Some(name) = args.environment_id.as_deref()
        && tool_ctx.step_context.environment_names.resolve(name)
            != Some(turn_environment.selection.environment_id.as_str())
    {
        return Err(FunctionCallError::RespondToModel(
            "apply_patch environment does not match the tool environment".to_string(),
        ));
    }
    let fs = turn_environment.environment().get_filesystem();
    let (patch_cwd, physical_cwd) = codex_apply_patch::checked_patch_cwd(
        cwd,
        workdir.as_deref(),
        fs.as_ref(),
        /*sandbox*/ None,
    )
    .await
    .map_err(patch_verification_error)?;
    args.check_patch_parents(
        &patch_cwd,
        &physical_cwd,
        fs.as_ref(),
        /*sandbox*/ None,
    )
    .await
    .map_err(patch_verification_error)?;
    prepare_parsed_patch(args, &patch_cwd, turn_environment)
        .await
        .map(Some)
}

async fn prepare_patch_request(
    patch_input: &str,
    turn_environment: &TurnEnvironment,
) -> Result<ApplyPatchRequest, FunctionCallError> {
    let args = codex_apply_patch::parse_patch(patch_input).map_err(patch_verification_error)?;
    prepare_parsed_patch(args, turn_environment.cwd(), turn_environment).await
}

async fn prepare_parsed_patch(
    args: ApplyPatchArgs,
    cwd: &PathUri,
    turn_environment: &TurnEnvironment,
) -> Result<ApplyPatchRequest, FunctionCallError> {
    let fs = turn_environment.environment().get_filesystem();
    let action =
        codex_apply_patch::verify_apply_patch_args(args, cwd, fs.as_ref(), /*sandbox*/ None)
            .await
            .map_err(patch_verification_error)?;
    let changes = convert_apply_patch_to_protocol(&action)?;
    Ok(ApplyPatchRequest {
        turn_environment: turn_environment.clone(),
        action,
        changes: Arc::new(changes),
    })
}

async fn execute_prepared_patch(
    request: &ApplyPatchRequest,
    tracker: Option<&SharedTurnDiffTracker>,
    tool_ctx: ToolCtx,
) -> Result<String, FunctionCallError> {
    let environment_id = &request.turn_environment.selection.environment_id;
    if let Some(tracker) = tracker {
        let step = &tool_ctx.step_context;
        let needs_root = {
            let mut diff = tracker.lock().await;
            diff.update_environment_count(step.environments.turn_environments().count());
            diff.needs_display_root(environment_id)
        };
        if needs_root {
            let roots = crate::session::turn::turn_diff_display_roots(step, environment_id)
                .or_cancel(&tool_ctx.cancellation_token)
                .await
                .map_err(|_| FunctionCallError::Blocked("tool call cancelled".to_string()))?;
            tracker.lock().await.update_environment_display_roots(roots);
        }
    }

    let emitter = ToolEmitter::ApplyPatch {
        changes: Arc::clone(&request.changes),
        auto_approved: true,
        cwd: RegisteredPath::new(environment_id.clone(), request.action.cwd.clone()),
    };
    let event_ctx = ToolEventCtx::new(
        tool_ctx.session.as_ref(),
        tool_ctx.step_context.turn.as_ref(),
        &tool_ctx.step_context.settings.model_info,
        &tool_ctx.call_id,
        tracker,
    );
    emitter.begin(event_ctx).await;

    let (output, delta) = apply_patch(request, &tool_ctx.step_context).await;
    emitter.finish(event_ctx, Ok(output), Some(&delta)).await
}

#[cfg(test)]
#[path = "apply_patch_tests.rs"]
mod tests;
