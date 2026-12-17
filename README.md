# SEN — Superintelligent Engine

SEN is Trung Ngo's personal fork of [OpenAI Codex](https://github.com/openai/codex), a coding agent that runs locally. The executable remains `codex`, and configuration and state remain in the shared Codex home.

**Execution defaults:** SEN runs commands with your account’s full access and no approval prompts unless you configure restrictions. To limit writes and allow approval requests, set `sandbox_mode = "workspace-write"` and `approval_policy = "on-request"` in `config.toml`.

## Install or update SEN

New releases support Apple Silicon macOS and x86-64 Linux. On Linux, the static musl CLI runs on Ubuntu 22.04 and Alpine without glibc or system OpenSSL. The separate voice helper requires glibc 2.35+ and working host audio.

```sh
curl -fsSL https://github.com/trungnt13/sen/releases/latest/download/install.sh | sh
codex
```

The installer verifies the complete target package (`sen-package-<target>.tar.gz`, or `asm-package-<target>.tar.gz` for historical releases) against its checksum manifest and installs `codex` with its `codex-code-mode-host` helper. Updates are manual: rerun the installer when you want to update. For older releases, use the `install.sh` attached to that release. OpenAI installers, npm, and Homebrew packages install upstream Codex, not this fork.

To use the `sen` spelling shown in command hints, add `alias sen=codex` to your interactive shell. Desktop still launches `codex`.

## Reference

- [SEN releases](https://github.com/trungnt13/sen/releases)
- [Fork guide](docs/porting-from-codex.md): intended differences, development, validation, and releases.
- [Repository instructions](AGENTS.md): applicable coding and compatibility rules.
- [Upstream Codex documentation](https://developers.openai.com/codex): shared features; installation and update instructions there are for upstream Codex.

This repository is licensed under the [Apache-2.0 License](LICENSE).
