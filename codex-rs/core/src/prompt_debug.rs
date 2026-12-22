use codex_core_plugins::CompositePluginProvider;
use std::sync::Arc;

use codex_api::ResponsesApiRequest;
use codex_exec_server::EnvironmentManager;
use codex_exec_server::ExecServerRuntimeOptions;
use codex_extension_api::ExtensionRegistry;
use codex_extension_api::UserInstructionsProvider;
use codex_login::AuthManager;
use codex_models_manager::manager::ModelCatalogSettings;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::SessionSource;
use codex_protocol::user_input::UserInput;
use codex_user_input::ResolvedUserInput;
use serde::Serialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::ThreadStoreBuilder;
use crate::config::Config;
use crate::resolve_installation_id;
use crate::responses_metadata::CodexResponsesRequestKind;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn::build_prompt;
use crate::state_db_bridge::StateDbHandle;
use crate::thread_manager::StartThreadOptions;
use crate::thread_manager::ThreadManager;

/// Build the model-visible `input` list for a single debug turn.
#[doc(hidden)]
#[tracing::instrument(skip_all)]
pub async fn build_prompt_input(
    mut config: Config,
    input: Vec<UserInput>,
    state_db: Option<StateDbHandle>,
    extensions: Arc<ExtensionRegistry<Config>>,
    user_instructions_provider: Arc<dyn UserInstructionsProvider>,
) -> CodexResult<Vec<ResponseItem>> {
    let input = crate::codex_thread::resolve_client_inputs(input).await?;
    config.ephemeral = true;

    let auth_manager =
        AuthManager::shared_from_config(&config, /*enable_codex_api_key_env*/ false)
            .await
            .map_err(|err| CodexErr::Fatal(err.to_string()))?;

    let local_runtime_paths = ExecServerRuntimeOptions::from_optional_paths(
        config.codex_self_exe.clone(),
        config.codex_linux_sandbox_exe.clone(),
    )?;

    let thread_store = ThreadStoreBuilder::from_config(&config, state_db.clone()).build();
    let installation_id = resolve_installation_id(&config.codex_home).await?;
    let startup = crate::build_startup_models(
        &config,
        Arc::clone(&auth_manager),
        installation_id,
        Arc::new(ModelCatalogSettings::disk(config.codex_home.to_path_buf())),
    );
    let thread_manager = ThreadManager::new(
        &config,
        startup,
        crate::CodexAppsToolsCache::default(),
        Arc::new(CompositePluginProvider::local_and_remote()),
        SessionSource::Exec,
        Arc::new(
            EnvironmentManager::from_codex_home(
                config.codex_home.clone(),
                Some(local_runtime_paths),
                config.http_client_factory(),
            )
            .await
            .map_err(|err| CodexErr::Fatal(err.to_string()))?,
        ),
        extensions,
        user_instructions_provider,
        /*analytics_events_client*/ None,
        crate::thread_manager::passthrough_image_store(),
        thread_store,
        crate::local_agent_graph_store_from_state_db(state_db.as_ref()),
        /*attestation_provider*/ None,
        /*external_time_provider*/ None,
    );
    let thread = thread_manager
        .start_thread(StartThreadOptions::new(config))
        .await?;

    let output = prepare_debug_input(&thread.thread.session, input)
        .await
        .map(|(input, _)| input.into_iter().map(Arc::unwrap_or_clone).collect());
    let shutdown = thread.thread.shutdown_and_wait().await;
    let _removed = thread_manager.remove_thread(&thread.thread_id).await;

    shutdown?;
    output
}

/// Captures a standalone request before transport-specific finalization.
#[derive(Serialize)]
pub struct PromptRequestAudit {
    schema_version: u32,
    scope: &'static str,
    limitations: [&'static str; 4],
    responses_lite: bool,
    base_instructions: BaseInstructions,
    request: ResponsesApiRequest,
}

/// Captures a fresh thread without entering the inference loop.
/// The caller owns thread startup and shutdown.
#[doc(hidden)]
#[tracing::instrument(skip_all)]
pub async fn build_prompt_request_from_thread(
    thread: &crate::CodexThread,
    input: Vec<UserInput>,
    output_schema: Option<Value>,
) -> CodexResult<PromptRequestAudit> {
    let input = crate::codex_thread::resolve_client_inputs(input).await?;
    let sess = &thread.session;
    let (prompt_input, step_context) = prepare_debug_input(sess, input).await?;
    use codex_model_provider_info::WireApi;
    let wire_api = step_context.turn.provider.info().wire_api;
    if wire_api != WireApi::Responses {
        let message = match wire_api {
            WireApi::ChatCompletions => "prompt-request does not audit Chat Completions requests",
            WireApi::GeminiInteractions => {
                "prompt-request does not audit Gemini Interactions requests"
            }
            WireApi::Responses => unreachable!("Responses is supported"),
        };
        return Err(CodexErr::UnsupportedOperation(message.into()));
    }
    // The audit includes the effective instructions even when they are carried in history.
    let base_instructions = sess.get_prompt_base_instructions().await;
    let top_level_instructions = if sess
        .current_window_uses_incremental_tools(&step_context)
        .await
    {
        None
    } else {
        Some(base_instructions.clone())
    };
    let mut prompt = build_prompt(prompt_input, &step_context, top_level_instructions);
    prompt.output_schema = output_schema;
    let metadata = sess
        .responses_metadata(step_context.as_ref(), CodexResponsesRequestKind::Turn)
        .await;
    let request = sess.services.inference().client.build_responses_request(
        &prompt,
        &step_context.settings.model_info,
        step_context.settings.reasoning_effort().cloned(),
        step_context.settings.reasoning_summary,
        step_context.settings.service_tier.clone(),
        &metadata,
        /*include_internal*/ false,
    )?;
    Ok(PromptRequestAudit {
        schema_version: 1,
        scope: "standalone_debug_turn",
        limitations: [
            "Fresh standalone turn; no resumed conversation history or inference request.",
            "Turn hooks, queued-input dispatch and user-input-triggered skill/plugin injections are not run.",
            "Tools reflect captured startup capabilities and selected persistence, not every configured or deferred tool.",
            "Authentication-dependent request metadata, transport finalization and server-side additions are excluded.",
        ],
        responses_lite: step_context.settings.model_info.use_responses_lite,
        base_instructions,
        request,
    })
}

#[tracing::instrument(skip_all)]
async fn prepare_debug_input(
    sess: &Arc<Session>,
    input: Vec<ResolvedUserInput>,
) -> CodexResult<(Vec<Arc<ResponseItem>>, Arc<StepContext>)> {
    let turn_context = sess.new_default_turn().await;
    // Prompt debugging builds a standalone request without entering run_turn.
    turn_context
        .turn_timing_state
        .mark_turn_started(std::time::Instant::now())
        .await;
    let step_context = sess
        .capture_step_context(Arc::clone(&turn_context), &CancellationToken::new())
        .await?;
    sess.record_step_context(step_context.as_ref(), /*with_input*/ false)
        .await?;

    if !input.is_empty() {
        let response_item = sess.response_item_from_user_input(&input);
        sess.record_conversation_items(
            turn_context.as_ref(),
            &step_context.settings.model_info,
            std::slice::from_ref(&response_item),
        )
        .await;
    }

    sess.record_step_world_state_if_changed(step_context.as_ref())
        .await?;
    let prompt_input = sess
        .clone_history()
        .await
        .for_prompt(
            &step_context.settings.model_info.input_modalities,
            sess.services.image_store.as_ref(),
        )
        .await;
    Ok((prompt_input, step_context))
}
