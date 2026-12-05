#[path = "agy_profile.rs"]
mod profile;

use crate::ExternalTurnOutcome;
use crate::InputBlock;
use crate::NativeRunFailed;
use crate::Prompt;
use crate::frames::FramePolicy;
use crate::process::ExternalProcess;
use crate::process::StderrPolicy;
use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use profile::HOME_DIR;
use profile::LOGIN_DIRS;
use profile::PrivateFile;
use profile::create_directory;
use profile::directory_exists;
use profile::link_native_login;
use profile::require_absent;
use serde_json::Value;
use serde_json::json;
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

pub struct AgyOptions {
    pub workspace: PathBuf,
    pub model: String,
    pub effort: Option<String>,
    pub conversation_id: Option<String>,
    pub system_instructions: String,
    pub mcp_server: Value,
}

pub struct AgyRuntime {
    workspace: PathBuf,
    model: String,
    effort: String,
    conversation_id: String,
    prepared: Option<PreparedTurn>,
    agent: Option<PrivateFile>,
    mcp_server: Value,
}

struct PreparedTurn {
    process: ExternalProcess,
    _mcp_config: PrivateFile,
    _login: PrivateFile,
}

impl AgyRuntime {
    pub fn clear_stale_login(workspace: &Path) -> Result<()> {
        profile::clear_stale_login(workspace)
    }

    #[tracing::instrument(skip_all)]
    pub async fn spawn(options: AgyOptions) -> Result<Self> {
        ensure!(
            matches!(
                options.model.as_str(),
                "gemini-4-hydrogen" | "gemini-4-neon"
            ),
            "Unknown AGY model"
        );
        let effort = options.effort.unwrap_or_else(|| "medium".to_owned());
        ensure!(
            matches!(effort.as_str(), "low" | "medium" | "high" | "xhigh" | "max"),
            "Unsupported AGY reasoning effort"
        );
        if let Some(id) = &options.conversation_id {
            Uuid::parse_str(id).context("Invalid Antigravity print conversation ID")?;
        }
        ensure!(
            options.workspace.is_absolute(),
            "Antigravity requires an absolute workspace path"
        );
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
        Ok(Self {
            workspace,
            model: options.model,
            effort,
            conversation_id: options.conversation_id.unwrap_or_default(),
            agent: Some(agent),
            mcp_server: options.mcp_server,
            prepared: None,
        })
    }

    pub fn validate_prompt(prompt: &Prompt) -> Result<()> {
        prompt_frame(prompt).map(drop)
    }

    pub fn session_id(&self) -> &str {
        &self.conversation_id
    }

    #[tracing::instrument(skip_all)]
    pub async fn prepare_turn(&mut self, cancel: CancellationToken) -> Result<()> {
        ensure!(!cancel.is_cancelled(), "Antigravity turn was not submitted");
        ensure!(
            self.prepared.is_none(),
            "Antigravity already prepared a print turn"
        );
        ensure!(
            directory_exists(&self.workspace, /*mask*/ 0o077)?,
            "Antigravity workspace is missing"
        );
        for (dir, mask) in LOGIN_DIRS.into_iter().chain(WORKSPACE_DIRS) {
            ensure!(
                directory_exists(&self.workspace.join(dir), mask)?,
                "Antigravity workspace is incomplete"
            );
        }
        ensure!(
            git_initialized(&self.workspace),
            "Antigravity workspace Git root is missing"
        );
        for relative in [".agents/hooks.json", ".agents/plugins", ".gemini"] {
            require_absent(&self.workspace.join(relative))?;
        }
        let workspace = self
            .workspace
            .to_str()
            .context("Antigravity requires a UTF-8 workspace path")?;
        let settings = json!({"useG1Credits": false, "trustedWorkspaces": [workspace]});
        // Keep the bridge bearer out of the agent definition and native trajectory.
        let mcp_config = PrivateFile::replace(
            self.workspace.join(".agents/mcp_config.json"),
            &serde_json::to_vec(&self.mcp_server)?,
        )
        .context("writing the private Antigravity MCP configuration")?;
        let login = link_native_login(&self.workspace.join(HOME_DIR))?;
        loop {
            let mut command = isolated_command("agy", &self.workspace);
            pass_network_env(&mut command)?;
            command
                .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
                .args([
                    "--agent",
                    AGENT_NAME,
                    "--model",
                    &self.model,
                    "--effort",
                    &self.effort,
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
            if !self.conversation_id.is_empty() {
                command.args(["--conversation", &self.conversation_id]);
            }
            let mut process =
                ExternalProcess::spawn(command, FramePolicy::AgyPrint, StderrPolicy::Discard)
                    .context("starting Antigravity print mode (requires agy on PATH)")?;
            let started = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(anyhow::anyhow!("Antigravity turn was not submitted")),
                id = self.confirm_init(&mut process) => id,
            };
            match started {
                Ok(Some(id)) => {
                    self.conversation_id = id;
                    self.prepared = Some(PreparedTurn {
                        process,
                        _mcp_config: mcp_config,
                        _login: login,
                    });
                    return Ok(());
                }
                Ok(None) => {
                    process.terminate().await?;
                    self.conversation_id.clear();
                }
                Err(error) => {
                    process.kill().await;
                    return Err(error);
                }
            }
        }
    }

    #[tracing::instrument(skip_all)]
    pub async fn run_turn(
        &mut self,
        prompt: &Prompt,
        events: mpsc::Sender<Value>,
        cancel: CancellationToken,
    ) -> Result<ExternalTurnOutcome> {
        let mut prepared = self
            .prepared
            .take()
            .context("Antigravity print turn was not prepared")?;
        ensure!(!cancel.is_cancelled(), "Antigravity turn was not submitted");
        let frame = prompt_frame(prompt)?;
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(anyhow::anyhow!("Antigravity turn interrupted")),
            result = read_turn(&mut prepared.process, &self.conversation_id, frame, &events) => result,
        };
        let cleanup = prepared.process.terminate().await;
        let result = result?;
        cleanup.context("cleaning up Antigravity print mode")?;
        Ok(ExternalTurnOutcome {
            result: Some(result),
            interrupted: false,
            submitted_steering_count: 0,
            failure: None,
        })
    }

    #[tracing::instrument(skip_all)]
    pub async fn shutdown(&mut self) -> Result<()> {
        let result = match self.prepared.take() {
            Some(mut prepared) => prepared.process.terminate().await,
            None => Ok(()),
        };
        self.agent.take();
        result
    }

    #[tracing::instrument(skip_all)]
    async fn confirm_init(&self, process: &mut ExternalProcess) -> Result<Option<String>> {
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
            if !self.conversation_id.is_empty()
                && *error == format!("conversation \"{}\" not found", self.conversation_id)
            {
                return Ok(None);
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
        ensure!(
            self.conversation_id.is_empty() || self.conversation_id == id,
            "Wrong Antigravity print conversation ID"
        );
        let init = &frame["init"];
        ensure!(
            init["permission_mode"] == "always-proceed"
                && init["model"] == self.model
                && init["agent"] == AGENT_NAME
                && init["cwd"]
                    .as_str()
                    .is_some_and(|cwd| Path::new(cwd) == self.workspace),
            "Antigravity did not confirm the requested model, agent, permissions, and workspace"
        );
        Ok(Some(id.to_owned()))
    }
}

#[tracing::instrument(skip_all)]
async fn read_turn(
    process: &mut ExternalProcess,
    id: &str,
    prompt: Value,
    events: &mpsc::Sender<Value>,
) -> Result<Value> {
    process.write_frame(prompt).await?;
    process.close_stdin();
    let send = async |frame| {
        events
            .send(frame)
            .await
            .context("Antigravity consumer closed")
    };
    let mut streamed = String::new();
    let mut previous_step = None;
    let result = loop {
        let mut frame = process
            .frames
            .recv()
            .await
            .context("Antigravity reader stopped")??;
        let step = &frame["step_update"];
        match frame["event"].as_str() {
            Some("step_update") if step["step_type"] == "agent_response" => {
                let Some(text) = step["text_delta"].as_str().filter(|text| !text.is_empty()) else {
                    continue;
                };
                ensure!(
                    step["conversation_id"] == id,
                    "Wrong Antigravity print update conversation ID"
                );
                let index = step["step_index"]
                    .as_u64()
                    .context("Antigravity print update omitted its step index")?;
                if previous_step
                    .replace(index)
                    .is_some_and(|previous| previous != index)
                {
                    send(json!({"type": "assistant_end"})).await?;
                    streamed.clear();
                }
                streamed.push_str(text);
                send(json!({"type": "assistant_delta", "text": text})).await?;
            }
            Some("result") => break frame["result"].take(),
            Some("init") => bail!("Duplicate Antigravity print init"),
            Some(_) => {}
            None => bail!("Invalid Antigravity print frame"),
        }
    };
    ensure!(
        result["conversation_id"] == id,
        "Wrong Antigravity print result conversation ID"
    );
    if result["status"] == "ERROR" {
        return Err(NativeRunFailed::new("Antigravity reported a print turn error", result).into());
    }
    ensure!(
        result["status"] == "SUCCESS",
        "Antigravity did not complete the print turn"
    );
    let status = process
        .wait_for_exit()
        .await
        .context("Antigravity print process did not exit after its result")?;
    ensure!(
        status.success(),
        "Antigravity print process exited with {status}"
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
    let frame = json!({"event": "user", "message": {"content": text}});
    ensure!(
        serde_json::to_vec(&frame)?.len() < FramePolicy::AgyPrint.input_limit(&frame),
        "Antigravity print input exceeds its frame limit"
    );
    Ok(frame)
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
