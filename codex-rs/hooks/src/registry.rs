use std::ffi::OsString;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_channel::Receiver;
use codex_config::ConfigLayerStack;
use codex_plugin::ExecutorPluginHookSource;
use codex_plugin::PluginHookSource;
use codex_protocol::ThreadId;
use codex_protocol::protocol::HookCompletedEvent;
use codex_protocol::protocol::HookEventName;
use codex_protocol::protocol::HookExecutionMode;
use codex_protocol::protocol::HookRunSummary;
use codex_protocol::shell_environment::scrub_non_inheritable_env_vars;
use tokio::process::Command;

use crate::EnvironmentHookSource;
use crate::HookEnvironmentExecutor;
use crate::HookListEntry;
use crate::InterruptOutcome;
use crate::InterruptRequest;
use crate::ModelRequestHookInput;
use crate::ModelRequestHookOutcome;
use crate::PermissionRequestOutcome;
use crate::PermissionRequestRequest;
use crate::PostCompactRequest;
use crate::PostToolUseOutcome;
use crate::PostToolUseRequest;
use crate::PreCompactOutcome;
use crate::PreCompactRequest;
use crate::PreToolUseOutcome;
use crate::PreToolUseRequest;
use crate::SessionEndOutcome;
use crate::SessionEndRequest;
use crate::SessionStartOutcome;
use crate::SessionStartRequest;
use crate::StatelessHookOutcome;
use crate::StopOutcome;
use crate::StopRequest;
use crate::UserPromptSubmitOutcome;
use crate::UserPromptSubmitRequest;
use crate::mcp::HookMcpExecutor;
use crate::types::Hook;
use crate::types::HookEvent;
use crate::types::HookPayload;
use crate::types::HookResponse;

#[derive(Default, Clone)]
pub struct HooksConfig {
    pub legacy_notify_argv: Option<Vec<String>>,
    pub feature_enabled: bool,
    pub bypass_hook_trust: bool,
    pub config_layer_stack: Option<ConfigLayerStack>,
    pub plugin_hook_sources: Vec<PluginHookSource>,
    pub plugin_hook_load_warnings: Vec<String>,
    pub shell_program: Option<String>,
    pub shell_args: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookListOutcome {
    pub hooks: Vec<HookListEntry>,
    pub warnings: Vec<String>,
}

#[derive(Clone)]
pub struct Hooks {
    environment: Arc<Vec<(OsString, OsString)>>,
    mcp_executor: Arc<dyn HookMcpExecutor>,
    async_cleanup_tasks: crate::bundled_cleanup::AsyncCleanupTasks,
    after_agent: Arc<[Hook]>,
    cleanup_handlers: Arc<[crate::bundled_cleanup::BundledCleanupHandler]>,
    plugin_hook_sources: Arc<[PluginHookSource]>,
    plugin_hook_load_warnings: Arc<[String]>,
}

impl Hooks {
    pub fn new(
        config: HooksConfig,
        _thread_id: ThreadId,
        mcp_executor: Arc<dyn HookMcpExecutor>,
    ) -> anyhow::Result<(Self, Receiver<HookCompletedEvent>)> {
        let (_result_sender, result_receiver) = async_channel::unbounded();
        let environment = Arc::new(std::env::vars_os().collect());
        let async_cleanup_tasks = crate::bundled_cleanup::AsyncCleanupTasks::new();
        let hooks = Self::from_config(config, mcp_executor, async_cleanup_tasks, environment);
        Ok((hooks, result_receiver))
    }

    pub fn reconfigured(&self, config: HooksConfig) -> Self {
        Self::from_config(
            config,
            Arc::clone(&self.mcp_executor),
            self.async_cleanup_tasks.clone(),
            Arc::clone(&self.environment),
        )
    }

    pub fn matches_plugin_hooks<'a>(
        &self,
        sources: impl IntoIterator<Item = &'a PluginHookSource>,
        warnings: impl IntoIterator<Item = &'a String>,
    ) -> bool {
        self.plugin_hook_sources.iter().eq(sources)
            && self.plugin_hook_load_warnings.iter().eq(warnings)
    }

    pub fn with_environment_hooks(
        &self,
        _sources: Vec<EnvironmentHookSource>,
        _executor: Arc<dyn HookEnvironmentExecutor>,
    ) -> Self {
        self.clone()
    }

    pub fn list_with_environment_hooks(
        &self,
        _sources: Vec<EnvironmentHookSource>,
    ) -> HookListOutcome {
        HookListOutcome::default()
    }

    pub fn with_executor_hooks(&self, executor_hooks: Vec<ExecutorPluginHookSource>) -> Self {
        let mut hooks = self.clone();
        hooks.cleanup_handlers = crate::bundled_cleanup::replace_executor_cleanup_handlers(
            &self.cleanup_handlers,
            executor_hooks,
        )
        .into();
        hooks
    }

    pub fn for_memory_consolidation(&self, executor_hooks: Vec<ExecutorPluginHookSource>) -> Self {
        let mut hooks = self.with_executor_hooks(executor_hooks);
        let executor_only: Vec<_> = hooks
            .cleanup_handlers
            .iter()
            .filter(|handler| handler.executor_scoped)
            .cloned()
            .collect();
        hooks.cleanup_handlers = executor_only.into();
        hooks
    }

    fn from_config(
        config: HooksConfig,
        mcp_executor: Arc<dyn HookMcpExecutor>,
        async_cleanup_tasks: crate::bundled_cleanup::AsyncCleanupTasks,
        environment: Arc<Vec<(OsString, OsString)>>,
    ) -> Self {
        let cleanup_handlers =
            crate::bundled_cleanup::collect_local_cleanup_handlers(&config.plugin_hook_sources)
                .into();
        let after_agent = config
            .legacy_notify_argv
            .filter(|argv| !argv.is_empty() && !argv[0].is_empty())
            .map(|argv| crate::legacy_notify::notify_hook(argv, Arc::clone(&environment)))
            .into_iter()
            .collect();
        Self {
            environment,
            mcp_executor,
            async_cleanup_tasks,
            after_agent,
            cleanup_handlers,
            plugin_hook_sources: config.plugin_hook_sources.into(),
            plugin_hook_load_warnings: config.plugin_hook_load_warnings.into(),
        }
    }

    /// Returns whether executor cleanup is queued or still running.
    pub async fn has_pending_cleanup(&self) -> bool {
        self.async_cleanup_tasks.has_pending_tasks().await
    }

    pub async fn shutdown(&self) {
        self.async_cleanup_tasks.shutdown().await;
    }

    pub fn startup_warnings(&self) -> &[String] {
        &[]
    }

    fn hooks_for_event(&self, hook_event: &HookEvent) -> &[Hook] {
        match hook_event {
            HookEvent::AfterAgent { .. } => &self.after_agent,
        }
    }

    pub async fn dispatch(&self, hook_payload: HookPayload) -> Vec<HookResponse> {
        let hooks = self.hooks_for_event(&hook_payload.hook_event);
        let mut outcomes = Vec::with_capacity(hooks.len());
        for hook in hooks {
            let outcome = hook.execute(&hook_payload).await;
            let should_abort_operation = outcome.result.should_abort_operation();
            outcomes.push(outcome);
            if should_abort_operation {
                break;
            }
        }
        outcomes
    }

    pub fn preview_session_start(&self, _request: &SessionStartRequest) -> Vec<HookRunSummary> {
        Vec::new()
    }

    pub fn preview_pre_tool_use(&self, _request: &PreToolUseRequest) -> Vec<HookRunSummary> {
        Vec::new()
    }

    pub fn preview_permission_request(
        &self,
        _request: &PermissionRequestRequest,
    ) -> Vec<HookRunSummary> {
        Vec::new()
    }

    pub fn max_permission_request_timeout(&self) -> Duration {
        Duration::ZERO
    }

    pub fn has_post_tool_use_match(&self, _name: &str, _aliases: &[String]) -> bool {
        false
    }

    pub fn has_blocking_pre_tool_use(&self, _names: &[&str]) -> bool {
        false
    }

    pub fn preview_post_tool_use(&self, _request: &PostToolUseRequest) -> Vec<HookRunSummary> {
        Vec::new()
    }

    pub async fn run_session_start(
        &self,
        _request: SessionStartRequest,
        _turn_id: Option<String>,
    ) -> SessionStartOutcome {
        SessionStartOutcome::default()
    }

    pub async fn run_pre_tool_use(&self, _request: PreToolUseRequest) -> PreToolUseOutcome {
        PreToolUseOutcome::default()
    }

    pub async fn run_permission_request(
        &self,
        _request: PermissionRequestRequest,
    ) -> PermissionRequestOutcome {
        PermissionRequestOutcome::default()
    }

    pub async fn run_post_tool_use(&self, _request: PostToolUseRequest) -> PostToolUseOutcome {
        PostToolUseOutcome::default()
    }

    pub fn preview_pre_compact(&self, _request: &PreCompactRequest) -> Vec<HookRunSummary> {
        Vec::new()
    }

    pub async fn run_pre_compact(&self, _request: PreCompactRequest) -> PreCompactOutcome {
        PreCompactOutcome::default()
    }

    pub fn preview_post_compact(&self, _request: &PostCompactRequest) -> Vec<HookRunSummary> {
        Vec::new()
    }

    pub async fn run_post_compact(&self, _request: PostCompactRequest) -> StatelessHookOutcome {
        StatelessHookOutcome::default()
    }

    pub fn preview_user_prompt_submit(
        &self,
        _request: &UserPromptSubmitRequest,
    ) -> Vec<HookRunSummary> {
        Vec::new()
    }

    pub async fn run_user_prompt_submit(
        &self,
        _request: UserPromptSubmitRequest,
    ) -> UserPromptSubmitOutcome {
        UserPromptSubmitOutcome::default()
    }

    pub fn preview_stop(&self, request: &StopRequest) -> Vec<HookRunSummary> {
        crate::bundled_cleanup::preview_for_event(
            &self.cleanup_handlers,
            crate::bundled_cleanup::stop_event_name(&request.target),
            matches!(request.target, crate::StopHookTarget::MemoryConsolidation),
        )
    }

    pub async fn run_stop(&self, request: StopRequest) -> StopOutcome {
        crate::bundled_cleanup::run_stop(
            &self.cleanup_handlers,
            &self.mcp_executor,
            &self.async_cleanup_tasks,
            request,
        )
        .await
    }

    pub fn preview_session_end(&self) -> Vec<HookRunSummary> {
        Vec::new()
    }

    pub async fn run_session_end(&self, _request: SessionEndRequest) -> SessionEndOutcome {
        SessionEndOutcome::default()
    }

    pub fn preview_interrupt(&self) -> Vec<HookRunSummary> {
        crate::bundled_cleanup::preview_for_event(
            &self.cleanup_handlers,
            HookEventName::Interrupt,
            /*executor_only*/ false,
        )
    }

    pub async fn run_interrupt(&self, request: InterruptRequest) -> InterruptOutcome {
        crate::bundled_cleanup::run_interrupt(
            &self.cleanup_handlers,
            &self.mcp_executor,
            &self.async_cleanup_tasks,
            request,
        )
        .await
    }

    pub fn execution_mode_for_event(&self, _event: HookEventName) -> Option<HookExecutionMode> {
        None
    }

    pub fn schedule_async_task(&self, task: impl Future<Output = ()> + Send + 'static) {
        tokio::spawn(task);
    }

    pub fn preview_model_request(&self, _request: &ModelRequestHookInput) -> Vec<HookRunSummary> {
        Vec::new()
    }

    pub async fn run_model_request(
        &self,
        _request: ModelRequestHookInput,
        _on_completed: impl FnMut(&HookCompletedEvent) + Send,
    ) -> (Vec<HookCompletedEvent>, ModelRequestHookOutcome) {
        (Vec::new(), ModelRequestHookOutcome::default())
    }
}

pub fn list_hooks(_config: HooksConfig) -> HookListOutcome {
    HookListOutcome::default()
}

pub(crate) fn command_from_argv(
    argv: &[String],
    environment: impl IntoIterator<Item = (OsString, OsString)>,
) -> Option<Command> {
    let (program, args) = argv.split_first()?;
    if program.is_empty() {
        return None;
    }
    let mut command = Command::from(codex_utils_process::background_command(program));
    command.args(args);
    command.env_clear();
    command.envs(environment);
    scrub_non_inheritable_env_vars(command.as_std_mut());
    Some(command)
}
