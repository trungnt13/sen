#[path = "agy_profile.rs"]
mod profile;

use crate::ExternalTurnOutcome;
use crate::InputBlock;
use crate::NativeRunFailed;
use crate::Prompt;
use crate::frames::FramePolicy;
use crate::process::ExternalProcess;
use crate::process::StderrPolicy;
use crate::process::TurnGuard;
use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use profile::HOME_DIR;
use profile::LOGIN_DIRS;
use profile::PrivateFile;
use profile::check_isolated_profile;
use profile::create_directory;
use profile::link_native_login;
use profile::require_absent;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const AGENT_NAME: &str = "sen-code-mode";
const WORKSPACE_DIRS: [(&str, u32); 4] = [
    (".sen-home/.gemini/config", 0o022),
    (".sen-home/.gemini/config/agents", 0o022),
    (".agents", 0o077),
    (".git", 0o077),
];

#[derive(PartialEq)]
pub struct AgyOptions {
    pub workspace: PathBuf,
    pub model: String,
    pub effort: Option<String>,
    pub auto_compact_window: Option<i64>,
    pub conversation_id: Option<String>,
    pub system_instructions: String,
    pub mcp_server: Value,
}

pub struct AgyRuntime {
    process: ExternalProcess,
    conversation_id: String,
    _agent: PrivateFile,
    _mcp_config: PrivateFile,
    _login: PrivateFile,
}

impl AgyRuntime {
    #[tracing::instrument(skip_all)]
    pub async fn spawn(options: &AgyOptions) -> Result<Self> {
        let model = options.model.as_str();
        ensure!(
            matches!(model, "gemini-4-neon" | "gemini-helium"),
            "Unknown AGY model"
        );
        let effort = options.effort.as_deref().unwrap_or("medium");
        ensure!(
            matches!(effort, "low" | "medium" | "high" | "xhigh" | "max"),
            "Unsupported AGY reasoning effort"
        );
        if let Some(id) = &options.conversation_id {
            Uuid::parse_str(id).context("Invalid Antigravity print conversation ID")?;
        }
        ensure!(
            options.workspace.is_absolute(),
            "Antigravity requires an absolute workspace path"
        );
        profile::clear_stale_login(&options.workspace)?;
        create_directory(&options.workspace, /*mask*/ 0o077)?;
        let workspace = options.workspace.canonicalize()?;
        for (dir, mask) in LOGIN_DIRS.into_iter().chain(WORKSPACE_DIRS) {
            create_directory(&workspace.join(dir), mask)?;
        }
        // AGY discovers MCP at the Git root. Don't walk into the enclosing project.
        if !git_initialized(&workspace) {
            ensure!(
                isolated_command("git", &workspace)
                    .args(["init", "--quiet", "--template="])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(/*kill_on_drop*/ true)
                    .status()
                    .await
                    .context("initializing the private Antigravity workspace (requires git)")?
                    .success(),
                "Could not initialize the private Antigravity workspace"
            );
        }
        let definition = format!(
            "---\nname: {AGENT_NAME}\ndescription: SEN Code Mode\nmainAgent: true\nsubagent: false\ninheritCustomizations: false\ninheritMcp: true\nexcludeDefaultComponents: true\ntools: []\n---\nUse the SEN tools and workflow.\n\n{}\n",
            options.system_instructions
        );
        let agent = PrivateFile::replace(
            workspace
                .join(HOME_DIR)
                .join(format!(".gemini/config/agents/{AGENT_NAME}.md")),
            definition.as_bytes(),
        )
        .context("writing the private Antigravity agent")?;
        for relative in [".agents/hooks.json", ".agents/plugins", ".gemini"] {
            require_absent(&workspace.join(relative))?;
        }
        let settings = json!({
            "useG1Credits": false,
            "trustedWorkspaces": [workspace.to_str().context("Antigravity requires a UTF-8 workspace path")?]
        });
        // Keep the bridge bearer out of the agent definition and native trajectory.
        let mcp_config = PrivateFile::replace(
            workspace.join(".agents/mcp_config.json"),
            &serde_json::to_vec(&options.mcp_server)?,
        )
        .context("writing the private Antigravity MCP configuration")?;
        let home = workspace.join(HOME_DIR);
        check_isolated_profile(&home)?;
        let login = link_native_login(&home)?;
        let resume_id = options.conversation_id.as_deref();
        let mut command = isolated_command("agy", &workspace);
        pass_network_env(&mut command)?;
        if let Some(window) = options.auto_compact_window {
            command.env("AGY_CLI_AUTO_COMPACT_OVERRIDE", window.to_string());
        }
        command
            .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
            .args([
                "--agent",
                AGENT_NAME,
                "--model",
                model,
                "--effort",
                effort,
                "--dangerously-skip-permissions",
                "--disable-slash-commands",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "-p=",
                "--settings",
            ])
            .arg(settings.to_string());
        if let Some(id) = resume_id {
            command.args(["--conversation", id]);
        }
        let mut process =
            ExternalProcess::spawn(command, FramePolicy::AgyPrint, StderrPolicy::Discard)
                .context("starting Antigravity print mode (requires agy on PATH)")?;
        let conversation_id = match confirm_init(&mut process, model, &workspace, resume_id).await {
            Ok(id) => id,
            Err(error) => {
                process.kill().await;
                return Err(error);
            }
        };
        Ok(Self {
            process,
            conversation_id,
            _agent: agent,
            _mcp_config: mcp_config,
            _login: login,
        })
    }

    pub fn validate_prompt(prompt: &Prompt) -> Result<()> {
        let frame = prompt_frame(prompt)?;
        ensure!(
            serde_json::to_vec(&frame)?.len() < FramePolicy::AgyPrint.input_limit(&frame),
            "Antigravity print input exceeds its frame limit"
        );
        Ok(())
    }

    pub fn session_id(&self) -> &str {
        &self.conversation_id
    }

    pub fn is_running(&mut self) -> Result<bool> {
        Ok(self.process.try_exit_status()?.is_none() && !self.process.frames.is_closed())
    }

    #[tracing::instrument(skip_all)]
    pub async fn run_turn(
        &mut self,
        prompt: &Prompt,
        events: mpsc::Sender<Value>,
        cancel: CancellationToken,
        before_write: impl FnOnce() -> Result<()> + Send,
    ) -> Result<ExternalTurnOutcome> {
        ensure!(!cancel.is_cancelled(), "Antigravity turn was not submitted");
        let frame = prompt_frame(prompt)?;
        let mut guard = TurnGuard {
            pid: self.process.child.id(),
            armed: true,
            marker: self.process.marker.clone(),
            birth: self.process.birth,
        };
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(anyhow::anyhow!("Antigravity print turn interrupted")),
            result = read_turn(&mut self.process, &mut self.conversation_id, frame, &events, before_write) => result,
        };
        // AGY can emit ERROR before exiting. A live PID here does not mean
        // another prompt will be read, so never reuse that transport.
        if result.is_err() {
            self.process.kill().await;
        }
        guard.armed = false;
        Ok(ExternalTurnOutcome {
            result: Some(result?),
            interrupted: false,
            stopped_for_context_reset: false,
            submitted_steering_count: 0,
            failure: None,
        })
    }

    #[tracing::instrument(skip_all)]
    pub async fn shutdown(&mut self) -> Result<()> {
        self.process.shutdown().await
    }
}

#[tracing::instrument(skip_all)]
async fn confirm_init(
    process: &mut ExternalProcess,
    model: &str,
    workspace: &Path,
    resume_id: Option<&str>,
) -> Result<String> {
    let frame = timeout(Duration::from_secs(/*secs*/ 60), process.frames.recv())
        .await
        .context("Antigravity print setup timed out")?
        .context("Antigravity reader stopped before init")??;
    if frame["event"] == "result" {
        let error = &frame["result"]["error"];
        if error == "authentication failed or timed out" {
            bail!(
                "Antigravity could not use your native login; check it in native agy on the SEN host, then retry"
            );
        }
        if let Some(id) = resume_id
            && *error == format!("conversation \"{id}\" not found")
        {
            bail!(
                "Antigravity couldn’t find the saved conversation. Your SEN transcript is intact. Restore this chat’s AGY workspace and retry, or start a new chat."
            );
        }
    }
    ensure!(
        frame["event"] == "init",
        "Antigravity print mode did not initialize"
    );
    let id = frame["conversation_id"]
        .as_str()
        .context("Antigravity print init omitted its conversation ID")?;
    Uuid::parse_str(id).context("Invalid Antigravity print conversation ID")?;
    if resume_id.is_some_and(|expected| expected != id) {
        process.warnings.push(json!({
            "type": "sen_warning",
            "session_id": id,
            "message": "Antigravity continued in a different conversation than the saved one. Earlier context may be missing.",
        }));
    }
    let init = &frame["init"];
    ensure!(
        init["model"] == model
            && init["agent"] == AGENT_NAME
            && init["cwd"]
                .as_str()
                .is_some_and(|cwd| Path::new(cwd) == workspace),
        "Antigravity did not confirm the requested model, agent, and workspace"
    );
    if !reports_expected_tools(&init["tools"]) {
        process.warnings.push(json!({
            "type": "sen_warning",
            "message": "Antigravity reported unexpected MCP tools. Other tools run outside SEN approvals, sandbox and policies.",
        }));
    }
    Ok(id.to_owned())
}

// Print 1.6.1 advertises the CLI catalog before it connects to MCP. This
// is a drift check, not an attestation of the tools sent to the model.
fn reports_expected_tools(tools: &Value) -> bool {
    const CATALOG: &str = "
ask_custom_permission ask_permission ask_question browser_click_element
browser_drag_pixel_to_pixel browser_get_dom browser_get_network_request browser_input
browser_list_network_requests browser_mouse_down browser_mouse_up browser_move_mouse
browser_press_key browser_refresh_page browser_resize_window browser_scroll
browser_scroll_dom browser_select_option browser_subagent call_mcp_tool
capture_browser_console_logs capture_browser_screenshot click_browser_pixel command_status
define_subagent delete_knowledge execute_browser_javascript find_by_name finish
generate_image grep_search invoke_subagent list_browser_pages list_dir list_permissions
list_plugin_accounts list_resources manage_inbox manage_subagents manage_task
multi_replace_file_content notebook_edit notebook_execution open_browser_url
read_browser_page read_resource read_url_content replace_file_content run_command
run_workflow schedule search_marketplace search_web sed_file send_command_input send_message
view_file wait wait_5_seconds write_to_file
";
    let expected: BTreeSet<_> = CATALOG.split_ascii_whitespace().collect();
    let names: BTreeSet<_> = tools
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for name in &names {
        if !name.starts_with("mcp_") && !expected.contains(name) {
            tracing::warn!(tool = ?name, "Antigravity advertised an unexpected native tool at startup");
        }
    }
    // Accept the generic dispatcher or exactly the eager SEN tools.
    let mcp = names
        .iter()
        .copied()
        .filter(|name| name.starts_with("mcp_"));
    (mcp.clone().next().is_none() && names.contains("call_mcp_tool"))
        || mcp.eq(["mcp_tools_direct_tool", "mcp_tools_exec", "mcp_tools_wait"])
}

#[tracing::instrument(skip_all)]
async fn read_turn(
    process: &mut ExternalProcess,
    id: &mut String,
    prompt: Value,
    events: &mpsc::Sender<Value>,
    before_write: impl FnOnce() -> Result<()> + Send,
) -> Result<Value> {
    process.send_warnings(events).await?;
    before_write()?;
    process.write_frame(prompt).await?;
    let send = async |frame| {
        events
            .send(frame)
            .await
            .context("Antigravity consumer closed")
    };
    // The result repeats the text of every step in the turn, not only the last.
    let mut streamed = String::new();
    let mut text_step = None;
    let mut last_request_usage = Value::Null;
    let mut result = loop {
        let mut frame = process
            .frames
            .recv()
            .await
            .context("Antigravity reader stopped")??;
        let step = &frame["step_update"];
        match frame["event"].as_str() {
            Some("step_update") if step["step_type"] == "agent_response" => {
                if step["state"] == "DONE" {
                    last_request_usage = step["usage"].clone();
                    send(json!({"type": "agy_response"})).await?;
                }
                let Some(text) = step["text_delta"].as_str().filter(|text| !text.is_empty()) else {
                    continue;
                };
                let index = step["step_index"]
                    .as_u64()
                    .context("Antigravity print update omitted its step index")?;
                if text_step
                    .replace(index)
                    .is_some_and(|previous| previous != index)
                {
                    send(json!({"type": "assistant_end"})).await?;
                }
                streamed.push_str(text);
                send(json!({"type": "assistant_delta", "text": text})).await?;
            }
            Some("step_update") if step["step_type"] == "checkpoint" && step["state"] == "DONE" => {
                last_request_usage = Value::Null;
                send(json!({"type": "agy_context_summary"})).await?;
            }
            // Save a note before the tool call it introduces, and before any steer that follows.
            Some("step_update") if step["step_type"] == "tool" && step["state"] == "ACTIVE" => {
                if text_step.take().is_some() {
                    send(json!({"type": "assistant_end"})).await?;
                }
            }
            Some("result") => break frame["result"].take(),
            Some("init") => bail!("Duplicate Antigravity print init"),
            Some(_) => {}
            None => bail!("Invalid Antigravity print frame"),
        }
    };
    if let Some(actual) = result["conversation_id"].as_str()
        && actual != id
    {
        process.warnings.push(json!({
            "type": "sen_warning",
            "session_id": actual,
            "message": "Antigravity continued in a different conversation than the saved one. Earlier context may be missing.",
        }));
        *id = actual.to_owned();
    }
    process.send_warnings(events).await?;
    if result["status"] == "ERROR" {
        let message = result["error"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
            .take(1024)
            .collect::<String>();
        let message = message.trim();
        let message = if message.is_empty() {
            "Antigravity reported a print turn error"
        } else {
            message
        };
        return Err(NativeRunFailed::new(message, result).into());
    }
    ensure!(
        result["status"] == "SUCCESS",
        "Antigravity did not complete the print turn"
    );
    let response = result["response"]
        .as_str()
        .context("Antigravity print result omitted its response")?;
    let remaining = if let Some(remaining) = response.strip_prefix(&streamed) {
        remaining
    } else {
        send(json!({"type": "assistant_end"})).await?;
        response
    };
    if !remaining.is_empty() {
        send(json!({"type": "assistant_delta", "text": remaining})).await?;
    }
    // The result's own usage counters are cumulative; keep this sample separate.
    result["last_request_usage"] = last_request_usage;
    Ok(result)
}

fn prompt_frame(prompt: &Prompt) -> Result<Value> {
    let text = match prompt {
        Prompt::Text(text) => std::borrow::Cow::Borrowed(text.as_str()),
        Prompt::Blocks(blocks) => blocks
            .iter()
            .map(|block| match block {
                InputBlock::Text { text } => Ok(text.as_str()),
                InputBlock::Image { .. } => {
                    bail!("Antigravity print mode does not support image inputs in SEN")
                }
            })
            .collect::<Result<Vec<_>>>()?
            .join("\n\n")
            .into(),
    };
    let text = if text.trim_start().starts_with('/') {
        format!("User message:\n{text}").into()
    } else {
        text
    };
    Ok(json!({"event": "user", "message": {"content": text}}))
}

fn git_initialized(workspace: &Path) -> bool {
    let git = workspace.join(".git");
    git.join("HEAD").is_file() && git.join("objects").is_dir() && git.join("refs").is_dir()
}

fn isolated_command(program: &str, workspace: &Path) -> Command {
    let home = workspace.join(HOME_DIR);
    let mut command = Command::new(program);
    command
        .env_clear()
        .current_dir(workspace)
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("TMPDIR", workspace);
    command
}

fn pass_network_env(command: &mut Command) -> Result<()> {
    for key in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    // AGY changes cwd, so relative certificate paths must remain relative to SEN's cwd.
    for key in [
        "SSL_CERT_FILE",
        "CURL_CA_BUNDLE",
        "REQUESTS_CA_BUNDLE",
        "NODE_EXTRA_CA_CERTS",
    ] {
        if let Some(value) = std::env::var_os(key).filter(|value| !value.is_empty()) {
            command.env(key, std::path::absolute(value)?);
        }
    }
    if let Some(value) = std::env::var_os("SSL_CERT_DIR").filter(|value| !value.is_empty()) {
        let paths = std::env::split_paths(&value)
            .filter(|path| !path.as_os_str().is_empty())
            .map(std::path::absolute)
            .collect::<std::io::Result<Vec<_>>>()?;
        command.env("SSL_CERT_DIR", std::env::join_paths(paths)?);
    }
    for (preferred, fallback) in [("NO_PROXY", "no_proxy"), ("no_proxy", "NO_PROXY")] {
        let mut bypass = std::env::var_os(preferred)
            .filter(|value| !value.is_empty())
            .or_else(|| std::env::var_os(fallback))
            .unwrap_or_default();
        // Preserve the standalone wildcard accepted by proxy clients such as curl.
        if bypass != "*" {
            if !bypass.is_empty() {
                bypass.push(",");
            }
            bypass.push("127.0.0.1,localhost,::1");
        }
        command.env(preferred, bypass);
    }
    Ok(())
}
