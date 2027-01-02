mod common;
#[cfg(target_os = "linux")]
#[path = "capability_discovery/mount_watch.rs"]
mod mount_watch;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use codex_exec_server::CAPABILITY_ROOTS_DISCOVER_METHOD;
use codex_exec_server::CapabilityRootDiscovery;
use codex_exec_server::CapabilityRootsDiscoverParams;
use codex_exec_server::CapabilityRootsDiscoverResponse;
use codex_exec_server::FileSystemSandboxContext;
use codex_exec_server::InitializeParams;
use codex_exec_server::InitializeResponse;
use codex_exec_server::WindowsSandboxSelection;
use codex_exec_server_protocol::CapabilityRootDiscoverRequest;
use codex_exec_server_protocol::EXEC_METHOD;
use codex_exec_server_protocol::FS_READ_FILE_METHOD;
use codex_exec_server_protocol::FsReadFileResponse;
use codex_exec_server_protocol::JSONRPCMessage;
use codex_exec_server_protocol::JSONRPCResponse;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::FileSystemSpecialPath;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_utils_path_uri::PathUri;
use common::exec_server::exec_server;
use pretty_assertions::assert_eq;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovers_a_complete_capability_bundle_in_one_request() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    write_file(
        &root.path().join(".codex-plugin/plugin.json"),
        r#"{
  "name": "demo",
  "interface": {"displayName": "Demo Plugin"},
  "mcpServers": "./config/mcp.json",
  "apps": "./config/apps.json"
}"#,
    )?;
    write_file(
        &root.path().join(".claude-plugin/plugin.json"),
        r#"{"name":"lower-priority-claude"}"#,
    )?;
    write_file(
        &root.path().join(".cursor-plugin/plugin.json"),
        r#"{"name":"lower-priority-cursor"}"#,
    )?;
    write_file(
        &root.path().join("config/mcp.json"),
        r#"{"mcpServers":{"demo":{"command":"demo-server"}}}"#,
    )?;
    write_file(
        &root.path().join("config/apps.json"),
        r#"{"apps":{"demo":{"connector_id":"connector-demo"}}}"#,
    )?;
    write_file(
        &root.path().join(".app.json"),
        r#"{"apps":{"fallback":{"id":"connector-fallback"}}}"#,
    )?;
    write_file(
        &root.path().join("skills/deploy/SKILL.md"),
        "---\nname: deploy\ndescription: Deploy the service.\n---\n\nDeploy instructions.\n",
    )?;
    write_file(
        &root.path().join("skills/deploy/agents/openai.yaml"),
        "policy:\n  allow_implicit_invocation: false\n",
    )?;
    write_file(
        &root.path().join("nested/.claude-plugin/plugin.json"),
        r#"{"name":"nested"}"#,
    )?;
    write_file(
        &root.path().join("nested/skills/audit/SKILL.md"),
        "---\nname: audit\ndescription: Audit the service.\n---\n",
    )?;
    write_file(
        &root.path().join("nested-cursor/.cursor-plugin/plugin.json"),
        r#"{"name":"cursor-nested"}"#,
    )?;
    write_file(
        &root.path().join("nested-cursor/skills/review/SKILL.md"),
        "---\nname: review\ndescription: Review the service.\n---\n",
    )?;

    let mut server = exec_server().await?;
    initialize(&mut server).await?;
    let root_uri = PathUri::from_host_native_path(root.path())?;
    let discovery = discover_root(&mut server, "demo@1", root_uri.clone()).await?;

    assert_eq!(discovery.id, "demo@1");
    assert_eq!(discovery.path, root_uri);
    assert_eq!(discovery.error, None);
    assert_eq!(discovery.warnings, Vec::<String>::new());
    let plugin = discovery.plugin.as_ref().expect("root plugin");
    assert_eq!(
        plugin.manifest.path,
        root_uri.join(".codex-plugin/plugin.json")?
    );
    assert!(plugin.manifest.contents.contains("Demo Plugin"));
    assert_eq!(
        plugin.mcp_config.as_ref().map(|file| &file.path),
        Some(&root_uri.join("config/mcp.json")?)
    );
    assert_eq!(
        plugin.apps_config.as_ref().map(|file| &file.path),
        Some(&root_uri.join("config/apps.json")?)
    );
    assert_eq!(
        discovery
            .namespace_manifests
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>(),
        vec![
            root_uri.join(".codex-plugin/plugin.json")?,
            root_uri.join("nested/.claude-plugin/plugin.json")?,
            root_uri.join("nested-cursor/.cursor-plugin/plugin.json")?,
        ]
    );
    assert_eq!(
        discovery
            .skills
            .iter()
            .map(|skill| (
                skill.instructions.path.clone(),
                skill
                    .metadata
                    .as_ref()
                    .map(|metadata| metadata.path.clone()),
            ))
            .collect::<Vec<_>>(),
        vec![
            (root_uri.join("nested-cursor/skills/review/SKILL.md")?, None,),
            (root_uri.join("nested/skills/audit/SKILL.md")?, None,),
            (
                root_uri.join("skills/deploy/SKILL.md")?,
                Some(root_uri.join("skills/deploy/agents/openai.yaml")?),
            ),
        ]
    );

    // Without an apps declaration, discovery returns the default .app.json.
    let mut manifest: serde_json::Value = serde_json::from_str(&plugin.manifest.contents)?;
    manifest
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("manifest must be an object"))?
        .remove("apps");
    write_file(
        &root.path().join(".codex-plugin/plugin.json"),
        &serde_json::to_string(&manifest)?,
    )?;
    let fallback = discover_root(&mut server, "demo@1", root_uri.clone()).await?;
    assert_eq!(fallback.error, None);
    assert_eq!(fallback.warnings, Vec::<String>::new());
    let apps = fallback
        .plugin
        .and_then(|plugin| plugin.apps_config)
        .ok_or_else(|| anyhow::anyhow!("missing fallback apps config"))?;
    assert_eq!(apps.path, root_uri.join(".app.json")?);
    assert_eq!(
        apps.contents,
        r#"{"apps":{"fallback":{"id":"connector-fallback"}}}"#,
    );

    server.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovers_cursor_plugin_without_reading_default_mcp_for_inline_servers()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    write_file(
        &root.path().join(".cursor-plugin/plugin.json"),
        r#"{"name":"cursor-demo","mcpServers":{"inline":{"command":"inline"}}}"#,
    )?;
    write_file(
        &root.path().join(".mcp.json"),
        r#"{"mcpServers":{"should-not-load":{"command":"wrong"}}}"#,
    )?;

    let mut server = exec_server().await?;
    initialize(&mut server).await?;
    let root_uri = PathUri::from_host_native_path(root.path())?;
    let discovery = discover_root(&mut server, "cursor@1", root_uri.clone()).await?;

    assert_eq!(discovery.error, None);
    assert_eq!(discovery.warnings, Vec::<String>::new());
    let plugin = discovery.plugin.expect("cursor plugin");
    assert_eq!(
        plugin.manifest.path,
        root_uri.join(".cursor-plugin/plugin.json")?
    );
    assert_eq!(plugin.mcp_config, None);
    assert_eq!(plugin.apps_config, None);
    assert_eq!(
        discovery
            .namespace_manifests
            .iter()
            .map(|manifest| manifest.path.clone())
            .collect::<Vec<_>>(),
        vec![root_uri.join(".cursor-plugin/plugin.json")?]
    );

    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn executor_legacy_missing_or_null_sandbox_cwd_keeps_absolute_requests_working()
-> anyhow::Result<()> {
    let workspace = tempfile::tempdir()?;
    std::fs::write(workspace.path().join("note.txt"), b"contents")?;
    write_file(
        &workspace.path().join("skills/demo/SKILL.md"),
        "---\nname: demo\ndescription: Demo.\n---\n",
    )?;
    let cwd = PathUri::from_host_native_path(workspace.path())?;
    let path = cwd.join("note.txt")?;
    let program = std::env::current_exe()?.to_string_lossy().into_owned();
    let process_policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry::new(
            FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            FileSystemAccessMode::Read,
        ),
        FileSystemSandboxEntry::new(
            FileSystemPath::Path { path: cwd.clone() },
            FileSystemAccessMode::Write,
        ),
    ]);
    let mut process_sandbox = FileSystemSandboxContext::from_permission_profile(
        PermissionProfile::from_runtime_permissions(&process_policy, NetworkSandboxPolicy::Enabled),
        cwd.clone(),
    );
    process_sandbox.windows_sandbox_selection = WindowsSandboxSelection::RestrictedToken;
    let read_policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry::new(
        FileSystemPath::Special {
            value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
        },
        FileSystemAccessMode::Read,
    )]);
    let read_sandbox = FileSystemSandboxContext::from_permission_profile(
        PermissionProfile::from_runtime_permissions(&read_policy, NetworkSandboxPolicy::Restricted),
        cwd.clone(),
    );
    let sandbox =
        FileSystemSandboxContext::from_permission_profile(PermissionProfile::Disabled, cwd.clone());
    let requests = [
        (
            EXEC_METHOD,
            serde_json::json!({
                "processId": "sandbox-cwd", "argv": [program, "--help"], "cwd": cwd,
                "env": {}, "tty": false, "sandbox": process_sandbox,
            }),
            "/sandbox",
            false,
        ),
        (
            FS_READ_FILE_METHOD,
            serde_json::json!({ "path": path, "sandbox": sandbox }),
            "/sandbox",
            false,
        ),
        (
            FS_READ_FILE_METHOD,
            serde_json::json!({ "path": path, "sandbox": read_sandbox }),
            "/sandbox",
            true,
        ),
        (
            CAPABILITY_ROOTS_DISCOVER_METHOD,
            serde_json::json!({ "roots": [{ "id": "root", "path": cwd, "sandbox": sandbox }] }),
            "/roots/0/sandbox",
            false,
        ),
    ];
    let mut server = exec_server().await?;
    initialize(&mut server).await?;

    for (method, request, sandbox_pointer, dynamic_workspace_restrictions) in requests {
        for (index, legacy_cwd) in [None, Some(serde_json::Value::Null)]
            .into_iter()
            .enumerate()
        {
            let mut request = request.clone();
            if method == EXEC_METHOD {
                request["processId"] = serde_json::json!(format!("sandbox-cwd-{index}"));
            }
            let sandbox = request
                .pointer_mut(sandbox_pointer)
                .and_then(serde_json::Value::as_object_mut)
                .expect("sandbox request");
            if dynamic_workspace_restrictions {
                // Both an explicitly empty root list and a root excluding note.txt run Full Access.
                let roots = if index == 0 {
                    Vec::new()
                } else {
                    vec![cwd.join("skills")?]
                };
                sandbox.insert("workspaceRoots".to_string(), serde_json::to_value(roots)?);
            } else {
                if let Some(legacy_cwd) = legacy_cwd {
                    sandbox.insert("cwd".to_string(), legacy_cwd);
                } else {
                    sandbox.remove("cwd");
                }
                sandbox.remove("workspaceRoots");
            }
            let request_id = server.send_request(method, request).await?;
            let response = server
                .wait_for_event(|event| match event {
                    JSONRPCMessage::Response(response) => response.id == request_id,
                    JSONRPCMessage::Error(error) => error.id == request_id,
                    JSONRPCMessage::Request(_) | JSONRPCMessage::Notification(_) => false,
                })
                .await?;
            let JSONRPCMessage::Response(response) = response else {
                anyhow::bail!("expected legacy {method} to succeed, got {response:?}");
            };
            if method == FS_READ_FILE_METHOD {
                let read: FsReadFileResponse = serde_json::from_value(response.result)?;
                assert_eq!(STANDARD.decode(read.data_base64)?, b"contents");
            } else if method == CAPABILITY_ROOTS_DISCOVER_METHOD {
                let discovery: CapabilityRootsDiscoverResponse =
                    serde_json::from_value(response.result)?;
                assert_eq!(
                    discovery.roots[0]
                        .skills
                        .iter()
                        .map(|skill| &skill.instructions.path)
                        .collect::<Vec<_>>(),
                    vec![&cwd.join("skills/demo/SKILL.md")?],
                );
            }
        }
    }

    server.shutdown().await?;
    Ok(())
}

async fn discover_root(
    server: &mut common::exec_server::ExecServerHarness,
    id: &str,
    path: PathUri,
) -> anyhow::Result<CapabilityRootDiscovery> {
    discover_root_with_sandbox(server, id, path, /*sandbox*/ None).await
}

async fn discover_root_with_sandbox(
    server: &mut common::exec_server::ExecServerHarness,
    id: &str,
    path: PathUri,
    sandbox: Option<FileSystemSandboxContext>,
) -> anyhow::Result<CapabilityRootDiscovery> {
    let response = discover_roots(
        server,
        vec![CapabilityRootDiscoverRequest {
            id: id.to_string(),
            path,
            sandbox,
        }],
    )
    .await?;
    let [discovery] = response.roots.as_slice() else {
        anyhow::bail!("expected exactly one discovered root");
    };
    Ok(discovery.clone())
}

async fn discover_roots(
    server: &mut common::exec_server::ExecServerHarness,
    roots: Vec<CapabilityRootDiscoverRequest>,
) -> anyhow::Result<CapabilityRootsDiscoverResponse> {
    let request_id = server
        .send_request(
            CAPABILITY_ROOTS_DISCOVER_METHOD,
            serde_json::to_value(CapabilityRootsDiscoverParams { roots })?,
        )
        .await?;
    let response = server.next_event().await?;
    let JSONRPCMessage::Response(JSONRPCResponse { id, result }) = response else {
        anyhow::bail!("expected discovery response, received {response:?}");
    };
    assert_eq!(id, request_id);
    Ok(serde_json::from_value(result)?)
}

async fn initialize(server: &mut common::exec_server::ExecServerHarness) -> anyhow::Result<()> {
    let initialize_id = server
        .send_request(
            "initialize",
            serde_json::to_value(InitializeParams {
                client_name: "capability-discovery-test".to_string(),
                resume_session_id: None,
            })?,
        )
        .await?;
    let response = server
        .wait_for_event(|event| {
            matches!(event, JSONRPCMessage::Response(response) if response.id == initialize_id)
        })
        .await?;
    let JSONRPCMessage::Response(JSONRPCResponse { result, .. }) = response else {
        unreachable!("wait predicate only accepts a response");
    };
    let _: InitializeResponse = serde_json::from_value(result)?;
    server
        .send_notification("initialized", serde_json::json!({}))
        .await?;
    Ok(())
}

fn write_file(path: &std::path::Path, contents: &str) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("test file should have a parent"))?;
    std::fs::create_dir_all(parent)?;
    std::fs::write(path, contents)?;
    Ok(())
}
