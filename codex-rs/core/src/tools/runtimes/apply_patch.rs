use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnEnvironment;
use codex_apply_patch::AppliedPatchDelta;
use codex_apply_patch::AppliedPatchFileChange;
use codex_apply_patch::ApplyPatchAction;
use codex_apply_patch::ApplyPatchOptions;
use codex_protocol::exec_output::ExecToolCallOutput;
use codex_protocol::exec_output::StreamOutput;
use codex_protocol::protocol::FileChange;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug)]
pub(crate) struct ApplyPatchRequest {
    pub(crate) turn_environment: TurnEnvironment,
    pub(crate) action: ApplyPatchAction,
    pub(crate) changes: Arc<HashMap<String, FileChange>>,
}

pub(crate) async fn apply_patch(
    req: &ApplyPatchRequest,
    step_context: &StepContext,
) -> (ExecToolCallOutput, AppliedPatchDelta) {
    let started_at = Instant::now();
    let fs = req.turn_environment.environment().get_filesystem();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let result = codex_apply_patch::apply_patch_with_options(
        &req.action.patch,
        ApplyPatchOptions::default(),
        &req.action.cwd,
        &mut stdout,
        &mut stderr,
        fs.as_ref(),
        /*sandbox*/ None,
    )
    .await;
    let stdout = String::from_utf8_lossy(&stdout).into_owned();
    let stderr = String::from_utf8_lossy(&stderr).into_owned();
    let failed = result.is_err();
    let exit_code = if failed { 1 } else { 0 };
    let delta = match result {
        Ok(delta) => delta,
        Err(failure) => failure.into_parts().1,
    };
    // Count committed paths, including changes made before a later patch failure.
    for change in delta.changes() {
        let move_path = match &change.change {
            AppliedPatchFileChange::Update { move_path, .. } => move_path.as_ref(),
            AppliedPatchFileChange::Add { .. } | AppliedPatchFileChange::Delete { .. } => None,
        };
        for path in
            std::iter::once(&change.path).chain(move_path.filter(|path| *path != &change.path))
        {
            if let Some(filename @ ("agents.md" | "agents.override.md")) = path
                .basename()
                .map(|name| name.to_ascii_lowercase())
                .as_deref()
            {
                step_context.session_telemetry.counter(
                    "codex.agents_md.edit",
                    /*inc*/ 1,
                    &[("filename", filename)],
                );
            }
        }
    }
    let output = ExecToolCallOutput {
        exit_code,
        stdout: StreamOutput::new(stdout.clone()),
        stderr: StreamOutput::new(stderr.clone()),
        aggregated_output: StreamOutput::new(format!("{stdout}{stderr}")),
        duration: started_at.elapsed(),
        timed_out: false,
    };
    (output, delta)
}
