# codex-core

This crate implements the business logic for Codex. It is designed to be used by the various Codex UIs written in Rust.

## Wine-exec integration tests

On x86-64 Linux, run the shared suite against the Windows exec server with
`bazel test //codex-rs/core:core-all-wine-exec-test`.

Local execution targets the host OS, Docker targets Linux, and Wine exec targets
Windows. Choose the skip macro by what the test depends on:

- `skip_if_target_windows!`: Windows target behavior.
- `skip_if_host_windows!`: Windows host constraints.
- `skip_if_remote!`: Local-only test behavior.
- `skip_if_no_remote_env!`: Remote-only test behavior.
- `skip_if_wine_exec!`: Wine-specific runner debt.

## Dependencies

Expects the binary containing `codex-core` to simulate the virtual
`apply_patch` CLI when `arg1` is `--codex-run-as-apply-patch`. See the
`codex-arg0` crate for details.

## Local MCP OAuth credentials

When the host supplies authentication for MCP servers, set the following
top-level option in `config.toml`.

```toml
mcp_oauth_credentials_store = "disabled"
```

This skips local MCP OAuth credential lookup on connection and reconnection.
Codex uses the headers or bearer token supplied for the server. Explicit local
OAuth login and token saves return a storage-disabled error. Deleting a token
skips the local stores, preserving existing credentials. Skill dependency
installation skips the automatic login step. The default policy is `"auto"`.

Enterprise MCP servers can use the signed-in account's grant with `"disabled"`.
Codex skips the fallback to a saved enterprise grant and preserves that grant
on logout.

## Runtime authentication (experimental)

Runtime authentication is off by default. To enable it in `config.toml`:

```toml
[features.runtime_agent_instances]
enabled = true
mode = "dual_header"
```

`dual_header` sends the existing actor credential and a fresh agent assertion.
`assertion_only` sends only the assertion. The latter requires backend support;
registration failures do not fall back to credential-only requests. Non-OpenAI
providers and third-party MCP authentication keep their existing behavior.

The same table in `requirements.toml` pins enablement and mode. A conflicting
explicit mode is rejected. The older boolean `runtime_agent_instances = true`
still works and uses the default mode (`dual_header`) unless requirements pin it.
Deliver typed requirements only to client versions that understand them.

The harness owns the runtime and its memory-only signing key. Ordinary token
refreshes reuse it; a different credential source or actor context requires a new
runtime. When runtime authentication is selected, legacy `AgentIdentity`
credentials migrate to saved OAuth credentials for the same actor and remove the
persisted signing key. If no matching actor credential exists, a supported
sign-in is required. Ordinary credential loading does not perform this migration.

Cloud-config bundle and requirements fetches retain their endpoint-restricted
bootstrap authentication, including refreshes after runtime initialization.
