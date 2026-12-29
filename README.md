# SEN — Superintelligent Engine

SEN is Trung Ngo's personal fork of [OpenAI Codex](https://github.com/openai/codex), a coding agent that runs locally. SEN shares configuration and state with Codex.

**Execution defaults:** New SEN sessions default to Full Access without approval prompts. Commands can write outside the workspace and access the network with your account’s privileges. Setting only `approval_policy` does not restrict access. To limit writes and allow approval requests, set `sandbox_mode = "workspace-write"` and `approval_policy = "on-request"` in `config.toml`.

## Install or update SEN

New releases support Apple Silicon macOS and x86-64 Linux. On Linux, the static musl CLI runs on Ubuntu 22.04 and Alpine without glibc or system OpenSSL. The separate voice helper requires glibc 2.35+ and working host audio.

```sh
curl -fsSL https://github.com/trungnt13/sen/releases/latest/download/install.sh | sh
sen
```

The installer verifies the complete target package (`sen-package-<target>.tar.gz`, or `asm-package-<target>.tar.gz` for historical releases) against its checksum manifest and installs `sen` and its `codex-code-mode-host` helper. Run `sen update` to update the full CLI package. If your version lacks this command, rerun the installer. For older releases, use the `install.sh` attached to that release. OpenAI installers, npm, and Homebrew packages install upstream Codex, not this fork.

`sen` and `codex` point to the same executable. Desktop and existing scripts can keep using `codex`. Older installers, including 0.180.1-alpha.3, provide only `codex`.

### Standalone servers

Run either command independently. Neither requires the CLI, changes its command links, or starts a service. Installers through 0.180.1-alpha.3 do not support these subcommands.

```sh
curl -fsSL https://github.com/trungnt13/sen/releases/latest/download/install.sh | sh -s -- app-server
curl -fsSL https://github.com/trungnt13/sen/releases/latest/download/install.sh | sh -s -- exec-server
```

- `sen-app-server` runs the headless app-server with its bundled helpers and resources, without the TUI.
- `sen-exec-server` runs the standalone executor without the CLI, app-server, or Code Mode host.

Both packages include private copies of `rg` and, on Linux, `bwrap`. They do not install these tools on your shell’s PATH. Linux sandboxing still requires permission to create user namespaces.

Run `sen-app-server update` or `sen-exec-server update` on the server host. Each command switches only its own installation to the latest release, including bundled helpers. Running processes keep their old version until restarted.

Ask the agent to “update” to update the package running its shell commands, or name the server and host to target another installation. The agent needs shell access there. If it cannot identify the package, it asks which installation you mean. A daemon’s private copy is separate and is not updated by these commands.

For a specific version, append `--release VERSION` to the installer command. The executor installer requires a packaged release, not an older single-binary archive.

## Reference

- [SEN releases](https://github.com/trungnt13/sen/releases)
- [Fork guide](docs/porting-from-codex.md): SEN differences and possible conflicts with upstream Codex.
- [Model providers](docs/model-providers.md): routing, credentials, native runtimes and provider-specific limits.
- [Repository instructions](AGENTS.md): development, validation and delivery.
- [Upstream Codex documentation](https://developers.openai.com/codex): shared features; installation and update instructions there are for upstream Codex.

This repository is licensed under the [Apache-2.0 License](LICENSE).
