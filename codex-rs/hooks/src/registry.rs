use std::ffi::OsString;
use std::sync::Arc;

use codex_plugin::ExecutorPluginHookSource;
use codex_plugin::PluginHookSource;
use codex_protocol::protocol::HookEventName;
use codex_protocol::protocol::HookRunSummary;
use codex_protocol::shell_environment::scrub_non_inheritable_env_vars;
use tokio::process::Command;

use crate::InterruptOutcome;
use crate::InterruptRequest;
use crate::StopOutcome;
use crate::StopRequest;
use crate::mcp::HookMcpExecutor;

#[derive(Default, Clone)]
pub struct HooksConfig {
    pub legacy_notify_argv: Option<Vec<String>>,
    pub plugin_hook_sources: Vec<PluginHookSource>,
}

#[derive(Clone)]
pub struct Hooks {
    mcp_executor: Arc<dyn HookMcpExecutor>,
    async_cleanup_tasks: crate::bundled_cleanup::AsyncCleanupTasks,
    pub notify: Option<Arc<crate::LegacyNotify>>,
    cleanup_handlers: Arc<[crate::bundled_cleanup::BundledCleanupHandler]>,
    plugin_hook_sources: Arc<[PluginHookSource]>,
}

impl Hooks {
    pub fn new(config: HooksConfig, mcp_executor: Arc<dyn HookMcpExecutor>) -> Self {
        Self::from_config(
            config,
            mcp_executor,
            crate::bundled_cleanup::AsyncCleanupTasks::new(),
            /*environment*/ None,
        )
    }

    pub fn reconfigured(&self, config: HooksConfig) -> Self {
        Self::from_config(
            config,
            Arc::clone(&self.mcp_executor),
            self.async_cleanup_tasks.clone(),
            self.notify
                .as_ref()
                .map(|notify| Arc::clone(&notify.environment)),
        )
    }

    pub fn matches_plugin_hooks<'a>(
        &self,
        sources: impl IntoIterator<Item = &'a PluginHookSource>,
    ) -> bool {
        self.plugin_hook_sources.iter().eq(sources)
    }

    pub fn with_executor_hooks(&self, executor_hooks: Vec<ExecutorPluginHookSource>) -> Self {
        if executor_hooks.is_empty()
            && !self
                .cleanup_handlers
                .iter()
                .any(|handler| handler.executor_scoped)
        {
            return self.clone();
        }
        let mut hooks = self.clone();
        hooks.cleanup_handlers = crate::bundled_cleanup::replace_executor_cleanup_handlers(
            &self.cleanup_handlers,
            executor_hooks,
        )
        .into();
        hooks
    }

    fn from_config(
        config: HooksConfig,
        mcp_executor: Arc<dyn HookMcpExecutor>,
        async_cleanup_tasks: crate::bundled_cleanup::AsyncCleanupTasks,
        environment: Option<Arc<Vec<(OsString, OsString)>>>,
    ) -> Self {
        let cleanup_handlers =
            crate::bundled_cleanup::collect_local_cleanup_handlers(&config.plugin_hook_sources)
                .into();
        let notify = config
            .legacy_notify_argv
            .filter(|argv| argv.first().is_some_and(|program| !program.is_empty()))
            .map(|argv| {
                Arc::new(crate::LegacyNotify {
                    argv,
                    environment: environment
                        .unwrap_or_else(|| Arc::new(std::env::vars_os().collect())),
                })
            });
        Self {
            notify,
            mcp_executor,
            async_cleanup_tasks,
            cleanup_handlers,
            plugin_hook_sources: config.plugin_hook_sources.into(),
        }
    }

    /// Returns whether executor cleanup is queued or still running.
    pub async fn has_pending_cleanup(&self) -> bool {
        self.async_cleanup_tasks.has_pending_tasks().await
    }

    pub async fn shutdown(&self) {
        self.async_cleanup_tasks.shutdown().await;
    }

    pub fn has_stop(&self, target: &crate::StopHookTarget) -> bool {
        let event = crate::bundled_cleanup::stop_event_name(target);
        self.cleanup_handlers.iter().any(|handler| {
            handler.event_name == event
                && (handler.executor_scoped
                    || !matches!(target, crate::StopHookTarget::MemoryConsolidation))
        })
    }

    pub fn has_interrupt(&self) -> bool {
        self.cleanup_handlers
            .iter()
            .any(|handler| handler.event_name == HookEventName::Interrupt)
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
