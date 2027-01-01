# SEN fork guide

This guide describes behavior that upstream changes can break. It does not prove that a change shipped. [Issue #464](https://github.com/trungnt13/sen/issues/464) lists outstanding upstream work.

[Baseline](#upstream-sync) · [Compatibility](#shared-compatibility-gate) · [Platforms](#platforms-and-ci) · [Runtime](#runtime-boundaries) · [System1](#system1) · [Context and tools](#context-and-tools) · [Agents](#agents-and-history) · [TUI](#tui-and-desktop)

## Upstream sync

The fork is [`trungnt13/sen`](https://github.com/trungnt13/sen) (`origin`). Its parent is [`openai/codex`](https://github.com/openai/codex) (`upstream`).

### Live backend model catalog

Last incorporated commit: `cfbdbdcc4a6308425c91e70d30fca332f1bdd530`, 2026-12-28. Subject: Support base-layout `Command+C` for TUI selection copy (#71421).

The baseline identifies the last full sync. The live catalog can differ from the bundled catalog. A catalog entry does not prove that inference is available.

An endpoint edit invalidates that provider’s TUI picker rows and pending replies, including the list of other destinations in a bound chat. Refresh the bootstrap provider’s metadata in the background even when another provider is active. Never wait for this refresh on `/new`. Existing threads keep their routes. For fresh TUI chats, the server resolves the destination before replacing an inherited model. Only a configured catalog or a successful provider refresh can establish absence. Cached and bundled rows alone cannot. Keep explicit model and effort choices independent, and never write the fallback to user settings.

### Shared config compatibility

SEN excludes managed policy, MDM and administrator controls. It skips Unix system `requirements.toml` and `managed_config.toml`, customer-hosted policy enrollment and managed gateways. Inherited compatibility code does not imply support for policy enforcement.

New SEN settings belong at the top level. Extra keys in strict upstream tables can prevent stock startup. A separate SEN profile keeps stock startup strict or free of warnings.

### Shared compatibility gate

- Preserve canonical rollouts, thread IDs and shared metadata. Protect recovery of active work, not the ability to reopen every legacy session. If a reader no longer understands a record or a model, route or adapter has retired, read the raw rollout and continue in a fresh session. Treat past actions as history, not instructions to repeat them. Do not retain obsolete components solely for resume, rewrite or delete history for compatibility, or silently redirect it to another provider.
- SEN-specific formats and migrations use separate versioned caches. A format conflict, migration number collision or checksum conflict requires a new SEN namespace. Applied migration checksums must not change.
- Wire extensions require explicit, versioned capabilities. Neither `experimentalApi`, client names nor client versions indicate support. Clients without the capability retain the standard behavior.

#### Known upstream cold-history limitation

Stock Codex can find a thread but return empty timeline, turn or item pages before resume. Accept this limitation only for ordinary text. Verify exact SEN cold reads, stock resume and warm reopen, and unchanged rollout bytes. Report the limitation, not a pass. Never extend it to voice, data loss, SEN regressions or other failures.

#### Upstream voice-history reader boundary

Older stock readers can skip `Frame`, `TurnInputAccepted` and `SessionEndInputSaved`. Exact voice interchange requires an independent reader with [upstream `5943d7acdf`](https://github.com/openai/codex/commit/5943d7acdf01b293c950397844dd37aa70779df4) or later. Saved records must not change to fit an older reader.

#### Compatibility checks

These checks do not authorize extra tests or paid matrices.

1. Identify all writers and readers, including stock clients. Trace caches, migrations, serialization, app-server responses, raw events and live notifications. For mandatory handshakes, inspect clients, fixtures and reconnects.
2. Verify default behavior. If affected, run clients with and without opt-in concurrently.
3. Before resume or cache warmup, check timeline, search, turn and item reads in separate private homes. Include new history from changed writers. Give a bounded sample to an independent supported stock reader.
4. Check read, resume, warm reuse, paging directions, hidden-only rows and cursors. Verify voice separately. Resume does not prove cold reads, replay or rendering.
5. Record backend and client executables, versions, hashes, hosts and `CODEX_HOME`. Identify unchecked platforms and readers. A launcher version does not identify the backend. Provider calls and package checks do not prove interoperability.

Stop for missing evidence or open findings. Ask if behavior changes or evidence is incomplete. Only legacy resume and the stock cold-history limitation above qualify for exceptions. If the checks pass, no further approval is needed.

For stock cache contamination by old ASM writers, recover manually. Verify reader, host, version, hash and home. Stop all writers. Back up the database and WAL/SHM. Isolate and rebuild only that cache. Preserve history and shared state. Never reuse the old writer there.

Check V1 producers separately from readers: `multi_agent_v1`, `create_spawn_agent_tool_v1`, `SpawnConfigVersion`, `spawn_agent_with_source`, `close_agent` and `resume_agent`. Check plaintext messages for `with_encrypted`, schema markers and `AgentMessage::Encrypted` producers.

## Platforms and CI

For CI and release targets, see the [build matrix](#release-and-installation). Mixed app-server and exec-server versions must remain compatible on these platforms. Windows support is best effort. Windows and Intel macOS builds are not required. Upstream changes to actions, toolchains, security or builds must not expand the matrix.

- [Blocking CI](../.github/workflows/blocking-ci.yml) and [postmerge CI](../.github/workflows/postmerge-ci.yml) use only manual `workflow_dispatch`. Neither is mandatory.
- Blocking CI checks workspace formatting and production Clippy results. Both standard targets cover `codex-cli`, `codex-tui`, `codex-core` and `codex-config`. Keep `--lib --bin codex -- -D warnings`. Exclude test targets, `cargo shear` and warning suppression.
- Postmerge CI includes optimized builds, packages, smoke checks, uploads, diagnostics and results for selected platforms.
- The [V8 canary](../.github/workflows/v8-canary.yml) does not run automatically on PRs. Apple Silicon uses `macos-15` and two Bazel jobs to limit memory use. The [CLA job](../.github/workflows/cla.yml) applies only to `openai`.

### Release and installation

| Target | Build | Optimization |
| --- | --- | --- |
| `aarch64-apple-darwin` | Hosted standard | No PGO |
| `x86_64-unknown-linux-musl` | Hosted static build for Ubuntu 22.04 and Alpine | Thin LTO, 4 codegen units, PGO |
| `x86_64-unknown-linux-musl-v3` | Independent local build | Fat LTO, 1 codegen unit, PGO |

The release programs are `codex`, `codex-app-server`, `codex-code-mode-host` and `codex-exec-server`. Release and postmerge builds use `opt-level = "s"` and abort on panic. The v3 package builds each program separately with its own optimization levels and layout. Linux Bubblewrap uses neither PGO nor the size override. Both Linux variants use explicit LLD RELR packing, including Bubblewrap. Native V8 uses a separate `fork-v8-local` build with `-Os` and `-O2` for hot paths.

The standalone executor excludes Core. All packages bundle private `rg` and, on Linux, `bwrap`. Readers accept historical ASM names and older Linux voice packages. New releases exclude legacy aliases and the GNU voice sidecar.

Disable automatic checks, prompts, daemon update loops and upstream downloads. An explicit update switches only the invoking package's `current` link to a verified newer Latest release. Visible links stay unchanged. `SEN_PACKAGE_BIN` identifies the shell host’s package.

### Release dependencies and resource limits

Tokio's test clock and JWT PEM fixtures are development dependencies. This includes the clock in test-support crates. Otherwise, workspace binary selection can enable these features in release builds.

SEN uses Tokio for the Linux desktop portal and the existing flate2 backend for ZIP deflate. MIME lookup is forward-only. OS information does not require serialization. TLS uses rustls, AWS-LC and native trust roots. There is no native-TLS fallback.

Ordinary SQLite pools have at most two connections. Each connection has a 2,000 KiB page cache. Goals and queues use 512 KiB. The musl jemalloc settings reduce idle memory use. Linux releases that abort on panic omit optional Rust unwind tables.

### GNU malloc startup limits

Native GNU/Linux builds use the system allocator. Before threads start, the CLI and Code Mode host limit glibc to two arenas unless `MALLOC_ARENA_MAX` is set.

Only the CLI sets the mmap threshold to 128 KiB. This lets glibc release large startup buffers separately without raising the adaptive threshold. Explicit mmap, trim or top-pad settings and `GLIBC_TUNABLES` disable this change.

Fewer arenas can increase contention. Separate mappings can add system calls. Neither change applies to the musl or macOS allocator.

### Tokio worker cap

The Linux x86-64-v3 musl PGO default is `min(available CPUs, 4)`. It requires explicit owner approval to change. Four workers give concurrent sessions more capacity than two. The limit controls memory and idle CPU use. This limit is not a measured optimum.

Other [Linux multi-thread builds](../codex-rs/arg0/src/lib.rs) use `min(available CPUs, 8)`. All Linux builds honor `TOKIO_WORKER_THREADS`. The [Code Mode host](../codex-rs/code-mode-host/src/main.rs) uses a current-thread runtime. macOS and Windows retain their defaults.

[Linux child creation](../codex-rs/utils/pty/src/linux_spawn.rs) requires threads that live as long as the process. Linux sends the parent-death signal when the creator thread exits. A worker limit cannot prevent this signal.

### File watcher events

SEN uses `notify` 9 to subscribe only to file changes. A missing skill root is watched through its nearest existing ancestor, such as `/etc` or the home directory. With upstream's `notify` 8, each file that another process opens there wakes the server, which then discards the event. Keep the event filter when you merge upstream watcher changes.

### SEN branding

The README, repository description, releases, workflows, terminal title, installer, TUI and CLI help use SEN. Hints use `sen`. OpenAI Codex retains credit. Branding excludes upstream product names, prompts, markers, identifiers, published assets, upstream installers and links.

Everything the fork owns uses `sen`, including model-visible text, `SEN_*` variables, new wire methods and new storage. Tool names must not contain the harness name. Native transcripts keep tool names, so a rename breaks saved chats. The native bridge server is `tools` (`mcp__tools__exec`).

**Saved data and wire names must not change for branding.** Other releases still use the original names. A second name breaks rollback, splits data, leaves deleted chats behind or disables features until every process restarts. The former name, ASM, remains only for these purposes:

- [Notes](../codex-rs/ext/history-notes/src/notes.rs) and the [install root](../scripts/install/install.sh) with its layout receipt keep their names on every home.
- `asm_thread_history_3.sqlite`, `asm_turn_metadata_4.sqlite`, the [Gemini thought](../codex-rs/codex-api/src/requests/gemini.rs) prefix and the [native context](../codex-rs/core/src/external_runtime/input.rs) kinds and saved Page wrapper keep their names until their format changes.
- `asmTranscript/enable` and `asm/interruptibleWait` connect TUIs and daemons of different releases.
- The [installer](../scripts/install/install.sh) and release checks read `asm-*` archives, last published in `v0.176.1-alpha.5`.
- The [Cursor SDK](../codex-rs/ext/external-runtime/src/cursor_sdk.mjs) still loads from its former default folder or `ASM_CURSOR_SDK_ROOT`.
- [V8 152.2.0](../.github/scripts/verify-fork-v8.py) stays pinned to its immutable `asm-v8-v` tags. Later V8 releases use `sen-v8-v`.
- The [local Cargo](../scripts/local-cargo.py) target lock must have the same name in every checkout.
- Local `dev-small` commands select one set of dependency features for the whole workspace. CLI builds also compile a small test target, so they share dependencies with the tests. `just codex` and `just exec` use `cargo run`, which cannot select that target, so they rebuild some dependencies after `just build-dev`.

Linux process labels differ from executable names. Other platforms retain upstream behavior.

| Process | `/proc/self/comm` | `argv[0]` |
| --- | --- | --- |
| CLI | `sen` | `sen` |
| Standalone app-server | `sen-app-server` | `sen` |
| Code Mode host and UI plugin helpers | `sen-code-host` | `sen-code-mode-host` |
| Standalone exec-server | `sen-exec-server` | `sen-exec-server` |

CLI sandbox and filesystem helpers retain upstream labels. A label failure gives a warning but does not stop startup. Name-based monitors must use the new labels.

Managed daemons that use the same executable and the packaged Code Mode sibling get their names at launch. Other processes can restart at startup to set the name. This must occur before they read the startup environment or create helper aliases. All trailing arguments remain visible and unchanged. File names, path and package discovery, parsing, helper dispatch, protocol identity and canonical help and error names do not change.

## Runtime boundaries

SEN preserves Desktop protocol and configuration compatibility. It retains canonical rollouts and the effective permissions and approval policy of each request. Desktop startup needs the inherited cloud configuration. SEN does not support Cloud conversations. A compatible config key or reader does not make a retired feature available.

| Area | SEN keeps | SEN excludes |
| --- | --- | --- |
| Execution | Local execution, Noise, Desktop SSH proxy, workspace delegation, `exec` and `review` | Direct exec-server transport and AWS signing, managed network proxy and credential broker, TCP tunnel, workload identity, `--oss` |
| Approvals | User review when policy permits it, legacy Guardian data and policy decoding | Guardian engines and pools, new Guardian context, automatic substitution of another reviewer |
| Automation | Plugin declarations, Desktop verification, allowlisted cleanup and historical records | Configurable lifecycle hooks, hook trust writes, hook execution, hook input rewrites and hook payload generation |
| Sessions | Ordinary history, resume, shared config and immutable migrations | External-agent import of configs or sessions, including its UI, RPCs, history APIs, flags and telemetry |
| Clients | Desktop `thread/realtime/*` RPCs, estimated audio durations, themes, Mermaid source and plain-text fallback | TUI voice, Cloud conversations, Dot, Work Pets, inline Mermaid, Windows MXC backend, voice host and WebRTC crates |

SEN rejects requests that require an unavailable reviewer. It captures the environment only for configured `notify`.

SEN accepts declarative `prefix_rule(...)`, `network_rule(...)` and `host_executable(...)` entries, not arbitrary Starlark. It keeps cross-platform PowerShell extraction and the web search, Bubblewrap and V8 crates. Removal of managed proxy execution does not bypass sandboxing or give network access.

Desktop SSH without the TUI uses the complete Unix headless package. An external `codex` command link points to `bin/codex-app-server`. The package supports direct stdio startup, `codex app-server daemon` lifecycle commands and `codex app-server proxy`. SEN keeps existing daemon selections. A new daemon home stages its own copy. An externally selected package can use the same files for both processes.

On Linux, TUI text copy uses OSC 52 with terminal clipboard support and available `wl-copy`, `xclip`, or `xsel` helpers. macOS keeps native clipboard access. On Linux, `auto` stores credentials in `auth.json`. Explicit `keyring` still selects the OS keyring.

### Full Access and restricted execution

SEN defaults to [Full Access](../codex-rs/utils/approval-presets/src/lib.rs) for new sessions, including local folders without projects. This sets `sandbox_mode = "danger-full-access"` and `approval_policy = "never"` at runtime. It does not write shared config or change protocol defaults.

- Full Access runs commands with the host account’s privileges, subject to OS controls. With `never`, SEN runs allowed operations without an execution prompt. It rejects operations that still need approval. Account verification and requests for user input remain separate.
- SEN keeps explicit settings, workspace restrictions and project distrust. Restricted profiles keep their approval defaults. The destination resolves implicit Full Access on TUI starts and on TUI or CLI forks. The source does not send an explicit grant.
- The built-in Full Access profile does not give project trust, even when a background task inherits it. Explicit legacy sandbox overrides keep [app-server trust handling](../codex-rs/app-server/src/request_processors/thread_processor.rs).
- SEN keeps per-command restrictions, saved permissions and narrower worker grants. On cold resume or fork, it evaluates the saved built-in Full Access profile again at the destination. The profile ID does not distinguish an explicit selection from a default.
- If a user chat has no saved permission record, SEN uses config as for a new chat. A crash during a checkpoint can cause this condition. A worker without a record or reusable profile gets read-only access unless an explicit override applies.
- If a required sandbox fails to start or saved sandbox paths cannot be reused, SEN does not silently substitute Full Access. Linux Bubblewrap and macOS Seatbelt enforcement remain separate from the V8 sandbox.
- The effective profile is the one on the execution host. With full disk read access, [local reads](../codex-rs/exec-server/src/local_file_system.rs) bypass the sandbox helper even if writes are restricted. On Linux, [app-server](../codex-rs/app-server/src/lib.rs) skips the [Bubblewrap probe](../codex-rs/sandboxing/src/bwrap.rs) when its startup profile is Full Access. A later thread selection cannot change this check. A host denial is not an approval request.

### Catalog-bound model providers

SEN continues interrupted native turns under the same conditions as HTTP turns. It continues automatically after a managed daemon restart. It also continues when Desktop sends an empty turn with trigger `resume_interrupted_task`. The native runtime owns its transcript, so SEN sends a short continuation prompt, not the original prompt.

### Minimal diagnostics

Keep existing app config and protocol shapes.

- The default is `diagnostic_log_capture = false`. This startup policy controls Rust stderr and file logs, persistent diagnostics, feedback ring and continuous tags, and other opt-in local capture. Neither `RUST_LOG` nor `log_dir` can override it.
- `diagnostic_log_capture = true` enables capture after the affected processes restart. Existing filters still apply. An explicit `log_dir` also routes SQLite logs unless managed `sqlite_home` overrides it. The Code Mode helper uses this policy, not inherited helper settings. Standalone helpers without user config require explicit opt-in.
- With capture off, SEN omits feedback capture and its tracing layers. It does not open or migrate diagnostic databases or run insertion, pruning or reclamation workers. Ordinary startup does not change historical files.
- SEN permits explicit reads of historical logs and local feedback ZIP export with consent. Thread deletion can remove old diagnostics on demand, but does not create missing files. Direct warnings, daemon startup and fatal stderr, exit status, protocol events, usage, security checks, history and operational state remain available.
- SEN rejects `feedback/upload` before collection. It has no Sentry uploads, Statsig, product analytics delivery or dashboard, OTLP exporters, TUI session recorder, unsolicited storage scans or rollout-trace replay. It keeps compatibility keys, trace propagation, `otel.metrics_exporter = "none"` and optional manual `runtime_metrics`. Manual metrics have no timer or network exporter. SEN rejects unsupported collectors. `doctor` and `debug trace-reduce` report that they are unsupported.
- SEN accepts shared analytics settings and the Desktop launch flag, but neither enables product analytics. The default Responses turn blob contains only `analytics_enabled = false`. Explicit client and configuration metadata and Guardian’s recorded-items flag can extend it. Session, thread, turn, window and subagent routing stay outside the blob. Realtime voice no longer adds a thread-source header.
- SEN does not attach Git observations, installation identity, tool inventory, execution settings, agent paths, turn ancestry, triggers, fork history or compaction diagnostics to that blob. Responses, image and search requests exclude MCP request context. Standalone search omits message history annotations and sampled-output replay data. Model selection, reasoning, permissions, hooks, MCP context and local history still use their own settings.
- `features.tool_registry.turn_metadata_includes_tool_info` preserves only the opt-in strict Responses Lite namespace ownership check. `executed_tool_call_metadata` and `connector_tool_result_passthrough` are retired. SEN does not attach a second copy of tool arguments or original connector result bodies to model requests. Saved history remains readable. With `guardian_root_handoff_context`, successful nested handoffs retain only recipients and their local history boundary. Like prior host observations, this evidence does not reload from JSON. Ordinary model input, tool outputs, local history and Desktop's `turn/diff/updated` still carry task content. A connected client controls its own analytics.

### System certificates on Linux

Linux HTTP clients [reuse decoded system certificates](../codex-rs/http-client/src/native_roots.rs) while the identity, size and timestamps of certificate files and directories match. Each new client checks this metadata and reloads the certificates if it finds a change. It does not cache a new result if it cannot check the metadata or if the metadata changed in the last two seconds. Configured CA bundles bypass the cache. This cache is Linux-only.

NFS can return stale metadata for a certificate file, directory or symlink target that changed on another host. New clients can continue to trust a removed CA until the change becomes visible. The two-second check applies when a client stores certificates, not when it reuses them. A local system trust store avoids this NFS risk.

### WebSocket startup and warmup

For new ChatGPT threads on the Codex backend with incremental tools, SEN connects while it captures tools. When startup commits to skipping the empty request, SEN prepares the first turn while its socket connects. It waits for the same worker before compaction or sampling. Neither a socket connection nor a non-generating warmup establishes request effort. The first prompt carries instructions and tool declarations. Each child starts a handshake with its own identity and route. It does not borrow a parent socket.

After the first successful app-server initialization on the default ChatGPT route, SEN checks for the account’s Apps cache file without decoding it. If the file is absent, SEN allows one stateless, read-only exchange with the built-in legacy Apps service. It uses cached credentials and stops on an authentication change, at shutdown or after five seconds. An idle server does not decode the tool list or publish a catalog.

Only the first matching client can use the replies. The account, home, transport, capabilities and authenticated requests must match. SEN accepts a listing only for the first shared startup fetch and only if the cache is still absent. A mismatch, error or expiry uses the ordinary request instead. The thread owns its client, catalog publication and tool calls.

For other automatic WebSocket warmups, including resumes and forks, an admitted regular turn can skip a speculative request. This is possible only before the worker commits to sending the speculative request. SEN reuses the connection. If the worker commits first, SEN finishes the warmup and reuses its continuation if compatible. This does not change explicit warmups, history uploads, runtime authentication, subagent tier selection or HTTP fallback. Cancellation during turn-start callbacks does not disconnect a pending warmup.

### Continue through model capacity failures

Top-level `continue_when_model_at_capacity = true` enables unlimited `ServerOverloaded` retries for ordinary requests and foreground compaction. Children inherit this setting. False or omission keeps upstream behavior.

- SEN retries the same model without restarting the task or deliberately replaying completed tools. The ordinary retry budgets remain separate.
- Without server advice, SEN waits 30, 60, 120, 240, then 300 seconds. Later local waits have a five-minute cap. A valid `Retry-After` takes precedence, even above five minutes. Its deadline includes reporting time.
- Structured HTTP 503 overloads go directly to the capacity wait, without the ordinary short retry burst. Other HTTP and non-Responses retry policies do not change.
- SEN reports the next delay, attempts and elapsed capacity wait. Cancellation and sampling-input preemption still apply. There are no periodic redraws or unlimited background-compaction retries.
- SEN keeps separate classifications for restricted capacity, Flex, quota, authentication and invalid requests. It does not classify error prose by string matching. Overload codes do not prove recovery. Incorrectly classified permanent disablement waits until cancellation. The retry policy does not guarantee completion.

### Standalone request audit

- SEN keeps `debug prompt-input`. `debug prompt-request` exports versioned JSON. It includes the effective base instructions, production request, ordered input and full advertised tool definitions. It also includes Responses Lite prefixes and the output schema, if available.
- The audit uses the app-server extension installer and request builder. Ordinary inference does not do audit work.
- The audit is ephemeral by default. Session records and persistent state-backed tools require `--allow-session-state`. The audit never dispatches queued input.
- The export identifies a fresh standalone debug turn, not a live-session capture or an exact transport capture. It lists omissions: history, hooks, input-triggered skill and plugin injections, uncaptured tools, authentication-dependent metadata and server additions.
- The audit does not send inference requests. Startup can still use the network or change state. Exports can contain sensitive instructions and tool content.

## System1

System1 selects reasoning effort for the next eligible request. It does not change the model, service tier, permissions or saved defaults. It runs in the shared backend, not the TUI. A client must use that backend. See [settings and default descriptions](../codex-rs/config/src/system1.rs) and [runtime eligibility](../codex-rs/core/src/session/system1.rs).

- Opt-in requires a selected `[system1]` profile, `features.step_model_switching` and `features.reasoning_effort_override`. Decisions uses HTTP, not the Responses WebSocket.
- System1 adapts ordinary roots and spawned children, not internal workers. All eligible routes use the same selector and limits.
- Ultra/Persistent and manual settings remain unchanged. System1 skips adaptation and warmup when fewer than two supported choices are within bounds. System1 does not clamp manual or fallback effort.

SEN accepts former `[adaptive_reasoning]` config, including deny-only roles. On resume, it accepts former rollout fields. It emits only canonical names and keeps layer precedence across spellings. Both tables in one layer cause rejection. Before a canonical write, SEN renames the old table if present. It rejects a conflicting write without changing the file.

### Preserve the cached prefix

System1 does not rewrite the prompt or restart a session to change effort. A settings receipt does not prove cache reuse.

- **OpenAI Responses**, including the public API: When the model supports [configuration updates](https://developers.openai.com/api/docs/guides/reasoning#change-reasoning-mid-conversation), request effort stays fixed. Trusted changes enter as appended updates at eligible steps.
- **Fireworks and Together:** System1 is disabled on both routes. A change to effort alone caused full cache misses on both. SEN checks the active HTTP route, not an unused default.
- **Antigravity (AGY):** System1 is disabled, including the choice at conversation start. In all measured runs, the first switch to an effort missed the prompt cache and read the complete conversation without the cache.
- **Other HTTP routes:** System1 selects effort once per context window. It keeps that effort through turns, resume and compaction. After successful compaction, it selects effort again. Speculative warmup cannot select effort before the task arrives.

On Fireworks, Together and Antigravity, warn at startup and handoff, reject System1 activation and keep manual effort controls available.

The first successful sample for a provider, wire API and model establishes request effort for that context window. SEN records the sent request setting, not the response echo. Tool-only replies count even without token usage. Failed attempts, interrupted streams and billing-only drains do not count. A catalog change can invalidate the original effort.

SEN saves a change of request baseline as host metadata on a response completion. Resume, rollback and forks use only completions in the surviving prefix. Older rollouts without completion evidence start from the next successful sample. Existing trusted updates still apply. Successful compaction starts a new window.

SEN saves the sampled effort and baseline separately from preferences. A manual selection takes precedence even if the user selects the same value again before restart. Compaction uses the original effort of the old prefix.

### Profiles and limits

| Setting | Default | Validation |
| --- | --- | --- |
| `enabled` | `false` | Opt-in only |
| `record_decisions` | `true` | With System1 active, save timing, IDs and effort (not content) in private `$CODEX_HOME/system1/v1-YYYY-MM-DD.jsonl` files outside history. Excludes ephemeral turns. Retain up to 30 UTC days or 32 MiB. `sen system1 report` accepts `--since 7d`, `--thread UUID` and `--group-by model` or `backend`. Unsampled decisions count only toward outcomes; fallback means a return to baseline. Crashes or failed writes can leave gaps. Older SEN can reject this key. |
| `profile` | Absent | A built-in or configured profile is required when enabled |
| `profiles.<name>` | No overrides | Explicit `protocol` (`openai` or `typesafe`), ASCII identifier `api_key_env`; optional full `endpoint` URL |
| `profiles.<name>.model` | `jev-1.16.0` for TypeSafe; required for OpenAI | Not blank when specified |
| `profiles.<name>.include_images` | `false` | Permits current-turn user images at this endpoint |
| `min_effort` / `max_effort` | `"low"` / `"max"` | Ordinary levels; `min_effort <= max_effort` |
| `decision_timeout_ms` | `1000` | 1–5000 ms |
| `max_context_bytes` | `8192` | 128–32768 UTF-8 bytes across all Decisions input items |
| `update_on` | `["turn_start", "tool_result"]` | Only these triggers |
| `decision_every_n_turns` / `decision_every_n_steps` | `1` / `"adaptive"` | Positive integers; the step interval also accepts `"adaptive"`. See [cadence rules](#space-decision-calls-by-turn-and-step). |
| `low_effort_description` / `medium_effort_description` / `high_effort_description` / `xhigh_effort_description` / `max_effort_description` | Built-in descriptions | Not blank; at most 4096 UTF-8 bytes each |
| `rubric_instructions` | Built-in rubric | Not blank; at most 4096 UTF-8 bytes |

Built-in profiles do not need a profile table:

| `system1.profile` | Protocol | Model | Key variable |
| --- | --- | --- | --- |
| `jev` | `typesafe` | `jev-1.16.0` | `JEV_API_KEY` |
| `decision_api` | `openai` | `gpt-6-luna` | `OPENAI_API_KEY` |

- A custom profile replaces a built-in profile of the same name in full. SEN validates all profiles. `backend` is an alias for `protocol`; they cannot occur together. Profile selection is optional only when disabled. SEN does not infer a connection or fall back from an unknown name.
- First use fixes the profile, protocol, endpoint, image permission and model for the session, even if credential lookup fails. SEN can retry missing credential lookup. An initialized client keeps its credentials. There is no automatic failover or adapter retry.
- The default endpoint is the official endpoint of the protocol. A custom endpoint receives credentials and bounded conversation evidence. SEN uses the full URL as supplied. It requires HTTPS except on loopback. URLs cannot contain credentials or fragments. Validation rejects blank URLs. Client construction rejects malformed destinations. SEN reads only the selected environment variable, not main-model authentication. It does not log keys, endpoints, evidence or attachments.

### Model-directed next response

When System1 is on and the route supports mid-conversation updates, eligible models can add an optional first line such as `// @exec: {"effort":"medium"}` to a useful Code Mode cell. The exec description lists the permitted levels, excluding Max. The directive shares the existing pragma with yield and output limits; it is not a nested tool.

A valid directive replaces the selector call for the next ordinary response only, even when it lowers effort. SEN records `skip_model_directive`, keeps the prior selector choice and does not count the directive as a selector decision. Normal cadence resumes afterward. Sampling consumes the directive, not speculative preparation or transport retries. Manual model or effort changes, new steering, System1 toggles and turn end invalidate it.

### Effort selection

Execution, history and selector input use the executing model ID. Shared policy uses the ID without its runtime prefix and, if present, its `claude-` prefix.

1. For each field, System1 checks the full ID, then the shared ID, then one family. A family pattern can match either ID. Matches are case-sensitive. One `*` matches zero or more characters. The pattern with the most literal UTF-8 bytes takes precedence, then lexical order. For example, `opus-*` covers Claude Code and Cursor. Empty keys, whitespace, control characters and multiple wildcards are not valid.
2. System1 checks configured bounds first. A model or family minimum replaces the tier minimum, which replaces the global minimum. Role limits replace global bounds but cannot widen model or tier limits. The role rubric applies last.
3. System1 removes unsupported levels. For Astra and Sol, Max is an option only on the first step of a user-initiated root turn. After an increase to Max, System1 checks the next eligible step regardless of the interval or quiet waits. Policy edits apply on the next turn.

#### Capability tiers

All versions and routes use [one family table](../codex-rs/core/src/session/system1_tier.rs). These limits do not change manual effort or catalog defaults.

| Tier | Families | Minimum |
| --- | --- | --- |
| Frontier | Astra, Sol, Opus, Fable, Neon | Low |
| Workhorse | Sonnet, all unlisted families | Medium |
| Cost-effective | Terra, Haiku, Luna | High |

System1 uses one rubric with effort descriptions for each tier. Custom descriptions take precedence. Levels below the tier minimum use general descriptions. `none` and `minimal` stay fixed. If set, `rubric_instructions` replaces the built-in rubric exactly as supplied.

Selector input includes the JSON-quoted model ID and description. The description is at most 1,024 UTF-8 bytes, or `unavailable`. `task_baseline_effort` is the task setting or catalog default. `last_effort` is the effort of the previous ordinary step in this turn. A missing effort is `unspecified`. The selector judges only the next response. Steering does not require an additional decision. Selector instructions and results do not enter the conversation.

### Evidence and privacy

- System1 gives priority to the latest genuine user message of the current turn, then a distinct original task. Recent assistant, tool and user evidence follows, newest first. It does not duplicate prompts, use a task from another turn or treat assignments as corrections. It excludes injected instructions, compaction output, encrypted reasoning and call arguments.
- Results of model-requested `get_additional_context` calls are ordinary tool evidence. This includes content that the model emits through Code Mode. The configured Decisions endpoint can receive excerpts. System1 does not separately add the store, its index or eager client context.
- System1 keeps both ends of truncated text and counts the truncation markers. It shares space without shortening a tool result that fits. It uses only a supplied name or the immediately preceding matching call. An invocation success flag is not an exit code or proof of completion.
- Byte caps are not token limits. System1 limits the rubric and effort descriptions separately from the evidence and baseline prefix. System1 splits evidence into ordered chunks of at most 8,192 UTF-8 bytes and prefers line breaks. It uses OpenAI messages or TypeSafe state strings. One TypeSafe chunk uses one string. Each item stays below 10K tokens.
- Only explicit profile `include_images` permits current-turn user attachments at that endpoint. System1 inspects 128–512 history or input items and 32–128 parts according to budget. It does not fetch remote URLs or send file IDs, previous attachments or tool images. It skips an image-only decision if there is no eligible image. Main-model input does not change.
- System1 sends only the first successfully sanitized inline PNG or JPEG, including resolved local images. Candidates have a total size limit of 8 MiB. The encoded URL has a separate limit of 4 MiB outside the text budget. System1 removes metadata. It resizes and pads JEV images without stretching (280–1568 px). It uses OpenAI low detail or the experimental TypeSafe multipart format. The deadline does not change. Images can increase cost and timeouts.

### Claude Code step activation

Claude Code uses the shared selector at turn start and after foreground [tool batches](https://code.claude.com/docs/en/hooks#posttoolbatch). After the first prompt it requires `per_turn_effort_active`. During a turn it requires `interrupt_send_now_v1`. Native agents and background work are not eligible. SEN does not restart the process or replay tools.

[Tool results alone do not activate a change](https://platform.claude.com/docs/en/build-with-claude/effort-per-message#when-the-new-level-starts). Only when effort changes, SEN applies and confirms `effortLevel`. It queues one [completion notice](../codex-rs/ext/external-runtime/src/claude_batch.rs) tracked by UUID before it releases the hook. The native transcript shows the notice as queued user input. The notice stays out of SEN history, steering and decision evidence.

### Execution and recovery

- The turn task takes in tasks and steering before it checks cadence, triggers and recovery. It renders evidence before client setup. It waits for the decision and validation. Publication is possible only within the original deadline and does not wait for a busy publication permit. The turn task captures immutable step settings. New evidence invalidates pending decisions, not applied settings. Cancellation, replacement, settings changes, shutdown or timeout make results stale and cause rejection.
- An empty `update_on` prevents warmup. Eligible non-native sessions send one synthetic low/medium warmup with minimal instructions, a pooled client and a three-second deadline. It can incur a charge. SEN discards the answer. At shutdown, it aborts and joins the warmup task. There are no retries or periodic pings.
- Request effort stays pinned and updates are append-only. The request projection omits effort updates without harness provenance. It keeps only the last complete envelope per adjacent run. Messages, reasoning, tool declarations and results separate runs. This also applies to filtered forks and replayed checkpoints, without history rewrites. Incremental checks determine whether to send full input. There is no forced reset.

#### Space decision calls by turn and step

A step is an ordinary model request, not a tool call. Turns 1, 1 + N, 1 + 2N, ... are selected. Step spacing resets each turn. Recovery does not reset each turn.

The default step policy, `"adaptive"`, starts at interval 1. After three matching accepted choices, the interval is 2. After four matching accepted choices of Medium or higher, it is 4. At Low or below, it stays at 2 once the streak reaches three. Without other skips or resets, the decision steps are 1, 2, 3, 5, 9, ... at Medium or higher and 1, 2, 3, 5, 7, ... at Low or below. A change in effort starts a streak of one. Steering, manual settings or mode changes, observed failures and recovery reset the streak. Observed failures include nested shell errors and Code Mode script errors or termination. Unknown results use normal spacing, so adaptive cadence can skip up to three steps before reassessment is due. A positive integer N sets fixed spacing. `1` checks every eligible step.

- After an accepted adaptive decision, System1 keeps the effort and streak if **all** direct results since that decision are quiet. This includes empty Code Mode yields, silent running commands, empty terminal polls, agent timeouts, unchanged SEN thread timeouts and uninterrupted sleeps. System1 counts the outer cell, not its nested calls. Mixed or unknown results use normal cadence. Steering, failures, settings changes and recovery take precedence. The main model still runs and counts as a step.
- In a selected turn, the first eligible step is due. After System1 accepts a current decision at step S, the next due step is S + N. This also applies if effort did not change. With `decision_every_n_steps = 2`, decisions occur before steps 1, 3, 5, ... if eligible and successful.
- Due steps must pass `update_on` and eligibility checks. Ineligible, failed, cancelled or superseded decisions do not advance spacing. System1 retries at a later eligible step with new bounded evidence when recovery permits.
- The stored selector choice stays the same between decisions and across skipped turns, except after a current main-step decision fails. A model directive changes only the sampled effort. For the next request and during cooldown or blocked recovery, System1 restores the latest trusted configured or manual baseline. If none is set, it uses the model default. An adaptive selection is not a baseline. Role bounds restrict choices, not configured or manual fallback. Unsupported models or efforts, Ultra/Persistent, cancellation and warmup-only failure do not change effort. A Decisions failure does not stop the main step.
- Each agent keeps its own recovery state across turns. A transient failure starts a one-second cooldown. Consecutive failures double it up to 30 seconds. After expiry, System1 probes at the next due eligible step. A cooldown skip does not extend the cooldown. The main turn does not sleep. There are no background recovery timers.
- Missing or invalid credentials, invalid requests, rejected settings and HTTP 4xx except 408/429 block Decisions until explicit off/on. Off/on resets recovery and makes the next eligible step due, even in a normally skipped turn. It does not clear health or reload initialized credentials. Restart is required to change cached credentials. Missing credentials are not cached. If the key is missing, setting it in the backend environment and toggling off/on permits a retry. HTTP credential failures retry with the same client.
- A current main decision clears health and resets recovery only if it passes the acceptance checks. This also applies if effort does not change. A warmup error affects health but does not activate main-step fallback. A warmup timeout does not change the failure count, cooldown or blocked state. Other warmup errors use normal recovery. Warmup success, cancellation and supersession do not clear health or set spacing.
- Children inherit cadence config, not counters or recovery. SEN counts an ordinary turn at its start, before setup, even if setup fails or the turn is cancelled. It does not count a continuation again. Warmup, compaction and transport retries do not count as ordinary steps or separate turns.
- Counters and recovery exist only at runtime. Resume, restart and eviction reset turn numbering to 1 without a history rewrite. Larger intervals reduce decision frequency. They can retain unsuitable effort and do not necessarily reduce runtime.

### Runtime status and diagnostics

- `/system1` toggles live mode only. Manual changes invalidate pending decisions and update the applicable baseline. They do not disable mode or change captured requests. Children copy mode once. They do not copy later toggles, health or counters. Live eviction and reload keep child mode, but backend restart does not. Assignments are separate from mailbox updates. If an encrypted assignment has no readable task, effort stays the same. SEN does not guess the task or send ciphertext.
- SEN sends mode revision and health at attachment, transitions and live child reload. It ignores stale revisions and reports errors even with diagnostics off. The display shows effort alone when off, `·auto` when healthy and `·err` on error. It uses the baseline before capture.
- SEN sends transient `turn/reasoningEffortUpdated` before eligible requests, including fallbacks. On a view switch, it restores captured effort by turn. It clears captured effort on a new turn or a manual change. It does not persist these notifications. It saves the effort in use in the turn record, then the chosen settings, even if no effort update enters history.
- `/system1 status` reads mode, effort, health, the session-fixed profile, protocol and model, and client initialization. It does not resolve credentials, send requests or wake threads. It distinguishes unresolved from initialized and initialized from successful. It shows only loaded runtime totals: completed decisions, setup failures, changes per accepted decision and wall time including preparation. It counts unchanged acceptances and omits warmup, skips, incomplete tasks and unavailable rates. It keeps child totals separate and resets totals on unload or restart. It does not infer costs, savings or rates from rollouts.
- SEN warns in yellow on a new failure episode or category. The warning includes fallback effort and any known cooldown or blocked state. SEN keeps typed HTTP and bounded transport classifications, legacy events and warmup deadline reporting. It does not expose raw errors. Traces contain only non-sensitive timing, backend and model data.

With `diagnostic_log_capture = true`, SEN appends sanitized credential failure, API outcome and acceptance metadata to the session’s `decision.jsonl`. It does not log evidence, rubric, bodies or authentication headers. With capture off, SEN creates no file or writer. Buffers and storage are bounded. The decision path does not wait for disk. SEN reports dropped records and writer failures separately. A crash can leave attempts without end records.

Deadlines limit result eligibility and local publication, not API latency. Preserved prefixes do not guarantee cache hits.

## Context and tools

These rules describe the context that SEN supplies to models and the tools that SEN exposes.

### Experimental deferred context

SEN enables `features.additional_context_getter` by default. Keep the upstream development stage. Set the feature to false for eager delivery.

On SEN-managed turns, always deliver application entries, task sources (including automation and goal objectives), and model-selected `injected_additional_context_keys` eagerly. Missing and empty lists do not add model exceptions. Keep built-in sections and native runtime input eager. Select entries only from the submitted client maps, not from step sections.

For remaining untrusted client entries, spend up to 2,048 estimated bytes in stable key order. Admit entries of up to 512 estimated UTF-8 bytes each, including names and framing. Apply the saved history output limit to named outputs. Defer the remaining entries. If small entries that would otherwise be clipped make the index too large, restore eager delivery for those entries, with the usual truncation. Then try the complete index once more. This saves an inference round for a small value without admitting an unlimited number of entries. The byte limit does not guarantee a token count.

- Publish a complete local [key index](../codex-rs/core/src/context/world_state/deferred_world_state_keys.rs) only when the model can find the local [getter](../codex-rs/core/src/tools/handlers/get_additional_context.rs). Name the getter with the keys. Use the effective route and model, including after switches, to determine whether nested Code Mode or namespaced tool search can find it. Use ordinary eager delivery for that submission if the getter is not accessible, the index has a collision, or the index is too large. Keep the original value for local lookup and recovery so Code Mode can select a part before it returns output. Keep the existing limits on eager delivery and model-visible tool results. Large direct results can still be truncated.
- On SEN-managed threads, a delivered client map replaces the active submission. Omission or null keeps the map across turns. `{}` clears it without changing recorded history. Store original values, kinds, and names in the local thread world-state checkpoint. Keep them across compaction and resume, for eager and deferred entries. Never use legacy turn-scoped checkpoints as thread submissions. Extension inputs, including automatic goal continuations, do not replace the client map.
- Explain the lifetime when client context becomes active. In eager and hybrid delivery, announce removals once, before replacement entries. Compare submissions, not delivery routes. Invalidate the old view if the client clears the map or changes an output name or trust kind. Also invalidate it for ambiguous names or an excessive removal list. Render any surviving entries and index again. Keep the index unchanged for edits to eager entries only. Invalidate previous reads if a deferred value changes under the same key. Retire a previously advertised index once when its last key becomes eager or disappears, unless a reset already invalidated it. Do not pin the notice as active context or change history.
- Record drained steers without waiting for tool discovery. Update the view before the model samples. Give context-only openers the same first sample as text. If several maps reach one sample, show earlier maps eagerly with their requests. Only the last map is available to the getter. If deferred keys differ from eager output names, associate both in the index. Use original keys for lookup. Full-history agents select independently from the inherited submission. Fresh agents start without it. Forks that inherit history without a submission retire the inherited active view and pins.

### Opt-in per-environment context

Keep upstream `per_environment_context` off by default. When on, it groups permissions and workspace details by environment. It appends scoped changes and does not change saved history. Keep upstream formatting and limits.

### Desktop app-context filtering

`app_context_filter` defaults to `[]`. On start, resume, and fork, [filter](../codex-rs/app-server/src/request_processors/app_context_filter.rs) only exact `###` sections outside code fences in `<app-context>` blocks with the heading `# Codex desktop context`. Keep unknown sections, surrounding instructions, per-turn context, and saved history.

### Context budget and compaction

The target for every provider is token budgeting with Memento. Budget-off summaries and compaction controlled by native providers are current limitations, not fallback designs for new integrations.

- Enable `features.token_budget`, `features.context_management.experimental_mode`, and `features.token_budget.use_history_notes_extension` by default, subject to managed restrictions. Do not warn about these defaults or the native Board. Catalog settings can adjust reminders, but cannot enable storage.
- With `token_budget` on, expose the upstream `get_context_remaining` and `new_context` tools. Explicit resets start a fresh window without a summary. SEN-managed HTTP routes use that same reset for manual compaction and automatic limits. Do not start or install background summaries, apply summary-only post-turn thresholds, or fall back to summarization. Only sessions with the budget off use upstream summary compaction.
- Guide the model to save useful notes at task boundaries and recover with notes and recall. Never require a save or a read to use a tool or change windows. Do not sample an extra reply for manual compaction. Report reset and persistence failures as turn errors. Include pending input in the HTTP limit estimate. A reminder for the old window must not prevent a hard-limit reset.
- On automatic mid-turn and agent-requested resets, keep the active user request or delegated assignment and recent steers as context, not as new submissions. Reserve space for the original task before later steers. Keep at most a quarter of the usable window and no more than 64,000 estimated tokens. Warn about possible truncation and prior actions. If mail starts the turn, keep the message that started it, including a result recorded before the first sample. Do not copy previous turns, tool exchanges, or unrelated mail as task input. Honor explicit retention policy. Manual resets do not carry the task automatically.
- On return to a large idle main chat, require a nonempty local note before opening a fresh window. Quote the most recent conversation in chronological order, not as new submissions. Limit the quote to 64,000 estimated tokens, one enabled task-boundary interval and the space left by pending input in half the usable window. Warn that notes may be outdated and earlier work may be omitted. Direct the agent to recall and current state. Do nothing while the user is away. Restore the last turn’s end time on resume. Use `idle_reset_secs` (default 7200, 0 disables) and `idle_reset_min_tokens` (default 250000).
- SEN chats with Code Mode have local plaintext Memento (`memo` and `recall`). With the token budget on, ignore `tools.history = false`, `tools.notes.enabled = false`, and `use_history_notes_extension = false`, and warn at startup. Internal isolated sessions and helper requests with the token budget off run without Memento. Temporary chats have the tools but keep notes only in memory. If the notes store cannot open, resets work without a note. Default `recent` to `names` when notes are on, and to `none` otherwise. Keep `content` opt-in. For automatic recent-note hints, send content only as Responses tool output. Other wire formats and native runtimes list names. Nested reads return data to JavaScript, not directly to the model. Do not request provider ingestion, hosted notes, or MCP hints. Inference requests and rollouts can include notes and retrieved text.
- For Claude, Cursor, and Antigravity, use `direct_tool` for `new_context` and `exec` for notes and recall. After the native turn drains and accounting finishes, retire its conversation. Install SEN's no-summary window and continue the task with a fresh provider session. Do not submit completed turns again or run tools again. Native runtimes do not support manual compaction. Omit the reset tool and reset reminders for temporary native chats: they cannot reopen a provider conversation.
- With the token budget on, use the same durable reset automatically at safe native boundaries. Before the next prompt, check the last request's input, not accumulated spending. Use the same reset point as HTTP routes: 90% of the effective window, or a lower positive `model_auto_compact_token_limit`. When deciding whether to keep cells for queued input, use the same verified Claude capacity as completion accounting, capped at the launch window. A changed window applies to an existing Claude conversation at its next reset. Do not send an extra prompt only because a completed turn crossed the threshold.
- Across a same-turn reset, pause new callbacks while the native conversation changes. Publish tool definitions for startup without granting callback authority. Resume only eligible cells in the same execution scope after startup and prompt admission. Cell eligibility must not veto an otherwise safe rollover. List their IDs for `wait` in the fresh window. Revoke cells after a scope change, failed handoff or turn termination. Do not replay a cell.
- Disable Claude's native summarizer for saved chats with rollover on. Check for rollover at safe foreground tool batches, independently of System1. Antigravity and Cursor can compact inside a provider turn. Report observed native compaction, invalidate stale usage, and enable the reminders again. Do not report a SEN reset. Do not retry an overflow with a summary or a replay. The Claude process owner must reject retirement if a continuation is waiting or activity has advanced beyond the recorded generation. Do not install a fresh window after an uncertain drain. Reject unsupported Antigravity attachments before rotating, including queued input.
- Record native reminders immediately before submission, as for HTTP. Never replay reminders. The record does not prove delivery: a launch canceled before submission can leave an undelivered reminder. Advise an orderly Memento reset before the next long step, not repeated saves instead of reset.
- In Claude, use measured main-request input and the pinned launch target for reminders and rollover before the first result verifies capacity. Keep reported headroom independent. Report the native boundary. Use the root compaction hook to restore the most recent admitted AGENTS.md snapshot. If it is empty, revoke earlier instructions explicitly, including instructions in a native summary. Do not inject a new user message or replay history.
- Report native headroom against the latest verified request and its effective window, not cumulative spending. Return unknown without a usable sample. Root chats use the catalog window unless explicitly configured.
- When the token budget, local notes, recall, and `new_context` are available, send a cost reminder once per window when active context reaches top-level `context_cost_reminder_tokens` (default 256,000; 0 disables). Use verified native usage for native runtimes. Skip the reminder if rollover would discard it or if a headroom reminder or fallback is due or already sent. The cost reminder does not consume either warning.
- With the same tools, send a task-boundary reminder each time active context reaches another multiple of top-level `task_boundary_reminder_tokens` (default 128,000; 0 disables). Send one reminder after a jump over multiple thresholds. Suggest a checkpoint and a fresh window when the agent switches focus or completes part of the task. This advice does not block work. Use the same usage source and skip rules as for the cost reminder. If both are due, send only the cost reminder, which gives the same advice.
- Give every fork a separate window ID, live and on cold resume. Append a new hint if the last hint the model saw names another window. Unlike upstream, keep inherited hints unchanged to preserve the cached prefix. Keep older root forks readable when their first checkpoint names the source window. Audio eviction replaces the prompt, so retire inherited window declarations there. Keep notes at their original authority and announce the new window once.
- Do not carry reset requests across executions or windows. Require resume if reset persistence is uncertain.

Store virtual note files in `asm_notes/asm_notes_1.sqlite` under the host SQLite home, by root session and owning thread. Keep ephemeral notes in memory. Keep the Board and automatic memory independent. Read owned original text from rollouts, not transcript projections. Exclude encrypted reasoning, legacy direct recovery calls and empty Memento-only results from successfully completed cells. Keep yield and termination headers so recall can recover cell IDs. Store image-aware window counts in `window_index_v2` separately from older `window_index_v1` counts. Keep Code Mode source and intentionally emitted output searchable, including in cells that also use Memento.

Allow explicit reads of named peers' saved notes and history in the same session, including after shutdown or cold resume. Do not wake the peers. Reject ambiguous peer paths. Cross-agent writes and appends require an active target turn. Isolate independent forks. Remove notes on permanent thread deletion.

When local notes, recall, and native Board tools are available together, include routing guidance in each fresh window. Tell agents to keep Board posts actionable without access to notes and not to copy note paths or contents to the Board. Tell them to cite full Board message IDs in checkpoints and supporting notes so peers in the session can find the evidence. Keep thread IDs for follow-up discussion. Do not replay Board traffic or wake peers on reset.

Keep upstream async and post-turn compaction off by default. Do not add thresholds for subagents. Use the captured step's model and budget for window status, reminders, and compaction. Before a mid-turn switch to a smaller window, do necessary rollover before draining new input.

### Automatic memory

- Keep automatic extraction and consolidation in V2. Write `memories_v2/memory_summary.md`, but do not inject it or a memory developer block into prompts. When memory use is on, expose read-only memory tools by default. Honor explicit `dedicated_tools = false`.
- Do not expose ad-hoc note writing. Leave legacy notes on disk and exclude their directory from consolidation inputs. Ignore obsolete `[memories]` `version` and `dual_write` settings. Do not migrate or delete V1 files or change saved chats. Explicit memory reset operates on the active V2 store.

Optional `[memories] extract_reasoning_effort` and `consolidation_reasoning_effort` use the existing effort type. Their defaults are `low` and `medium`, independently of the parent. Keep models and other memory behavior unchanged.

### Defer built-ins in Code Mode Only

Gemini’s direct default and Together’s mixed mode are gaps to close, not precedents for new tools.

Enable `code_mode`, `code_mode_only`, `code_mode_tool_search`, `code_mode_prewarm`, `code_mode_only_strict_3p_tools`, and `defer_image_generation` by default. Keep their upstream development stage. Default `features.multi_agent_v2.non_code_mode_only` to false so enabled agent tools follow the tool mode. Do not enable agents or the Board as a side effect.

Keep model catalog overrides. Without an override, `code_mode_only = false` selects mixed mode. `code_mode = false` alone turns off both modes. Explicit `code_mode_only = true` still requires Code Mode.

When `code_mode_tool_search` provides nested ranked search in Code Mode Only, defer these tools:

- The agent Board and agent management (`spawn_agent`, `list_agents`, `followup_task`, `wait_agent`, `interrupt_agent` or `stop_agent`).
- Standalone web search and the three MCP resource helpers.

Keep short routing hints on `tool_search`. Return the effective namespaced declarations, including catalog overrides, through search and `ALL_TOOLS`. Keep execution, approval, storage, and tool enablement unchanged.

In SEN-managed Code Mode Only, show inline signatures for the effective standard nested tools. Include the context getter, deferred agent list, spawn, follow-up and wait tools. Also include patch, shell, stdin, headroom and ranked search. Use the existing schema renderer and effective bindings. Keep required arguments, constraints, configured waits, and platform guidance. Preserve custom contracts and rich permission schemas. Keep complete nested definitions in `ALL_TOOLS` and full deferred results in search. Use the same entry for initial and incremental delivery. Tell agents to read necessary indexed keys with independent work in one cell and reuse reads only while the same index is current.

Expose all nine local Memento operations only inside Code Mode, regardless of the model's opt-in flag or direct namespace preferences. With ranked nested search, defer their full declarations. Keep typed results in JavaScript and emit only what the model needs. Use `await tools.memo__write_file({path, text})`, then a separate `new_context`; recover with `tools.memo__read_file` and `tools.recall__search_contents`. Limit `memo.read_file` and `recall.read_item` results to 24,000 serialized bytes, and lists and searches to 8,000, within the caller's output budget. Keep shared path, peer, and pagination rules at namespace scope. Use short defaults on operations for flattened providers. Keep types, field names, limits, offset semantics, and model overrides. Do not publish direct schemas or fall back to direct calls.

When porting Memento, check tool routing separately from storage. Inspect the serialized request for direct tools, then verify typed results through a live save → reset → read → recall sequence on HTTP and native bridges.

Honor excluded namespaces and direct-only preferences for tools that support direct calls. Do not remove a client search tool to defer built-ins. Keep direct and mixed modes, hosted web search, messaging, other waits, and other built-ins unchanged.

Describe `mcp__codex_tui` as managing Codex threads. Mention worktrees only when the TUI serves those tools.

Use a fresh JavaScript context for each `exec`, even when the [runtime](../codex-rs/code-mode-protocol/src/description.rs) reuses the underlying isolate. A shared Code Mode host does not share cell state. Preserve tool routing and session isolation across yields, cancellation, and reuse.

These review budgets overlap. They are not runtime limits. Never truncate tool contracts to meet them.

Measure serialized Code Mode Only tools, including Responses Lite `additional_tools`, with o200k on the read-only Linux Terra 6.1 CLI with agents, Memento and no connectors. Count decoded nested text and compact wire JSON for direct tools and namespaces. Compare total cost, success and retrieval-only rounds separately.

| Surface | Review budget (tokens) |
| --- | --- |
| Agent list / follow-up / spawn / context getter | 50 / 45 / 135 / 70; 300 combined |
| Shell / stdin / search / patch / headroom | 300 / 240 / 130 / 35 / 35 |
| Recall items / windows / read / search | 190 / 90 / 120 / 265 |
| Memo append / list / read / search / write | 75 / 115 / 145 / 130 / 75 |
| Memento namespaces combined / whole tools array | 1,350 / 5,000 |

### MCP resource tools

Top-level `mcp_resource_tools_enabled` defaults to `true`. False removes registration, calls, and declarations for `list_mcp_resources`, `list_mcp_resource_templates`, and `read_mcp_resource` from direct tools, Code Mode, and `ALL_TOOLS`. True keeps the existing registration conditions. Keep MCP connections, other server tools, apps and plugins, and the shared TypeScript preamble independent. Apply this setting at config load. Do not add live reload or change history.

### Web search copyright instruction visibility

Top-level `include_web_search_copyright_compliance` defaults to `true`. False removes only the terminal Copyright compliance subsection from local `web.run` descriptions. Keep the preceding quotation and word limits, arguments, execution, search modes, history, hosted `web_search` instructions, and model safeguards. If the subsection changes or is not last, warn and keep the full description. Apply the setting to standalone cached, indexed, and live modes.

### Skill invocation policy

An explicit `policy.allow_implicit_invocation` in a skill's `agents/openai.yaml` takes precedence. Otherwise, `disable-model-invocation: true` in `SKILL.md` front matter hides the skill from the automatic model catalog, but permits explicit invocation. A missing flag keeps automatic visibility.

### Role-scoped skill visibility

Optional `allowed_agent_roles` in `[[skills.config]]` limits normal catalog visibility and selection to listed child roles. Example: `name = "review"`, `enabled = true`, `allowed_agent_roles = ["reviewer"]`.

- Match the current child's explicit role, not its ancestor or the displayed TUI view. Omit the setting to keep visibility. `[]` hides matching skills from all roles.
- Roots, ordinary Sides, saved user forks, and unnamed or nonmatching children do not match. Reviewer children match in fresh or V2 full-history context. Resume restores their role.
- Keep parent enablement and permissions. Role overrides can deny access to the catalog entry but cannot re-enable skills. Keep scope restrictions when another matching selector enables the skill.
- Share local snapshots for identical effective visibility. Do not key them by task, thread, or raw role. Apply scope in config-aware and cwd caches. Keep stable prompt lists, append-only availability updates, and existing context budgets.
- Limit only visibility. Do not limit access or change filesystem, script, sandbox, network, or approval permissions. History can keep old lists or skill content that an agent already read. Never remove this information from history.

### Shell snapshots

Use only `shell_snapshot_v2`, on by default. It keeps the login environment in executor memory for Unix shells in the selected working directory. On the local machine, a chat and its subagents share one capture. Startup files do not see `CODEX_THREAD_ID` or `CODEX_PERMISSION_PROFILE`; each command still gets its own values. Do not share remote executor captures or credential-protected captures. Other commands, including `!` commands, use normal login startup.

SEN removed v1 because it wrote the login environment, including API keys, to plaintext files in `$CODEX_HOME/shell_snapshots`. Accept but ignore the retired `shell_snapshot` key. Do not port upstream changes to `core/src/shell_snapshot*.rs`, v1 snapshot tasks and caches, or wrappers that source a snapshot file. Keep `shell-command/src/shell_snapshot*.rs`, which v2 uses.

### Background terminal waits

Put orchestration and patch-literal safety guidance in Code Mode `exec` after the built-in or catalog description. Distinguish results that the model needs together from results that permit immediate follow-up or need a model decision.

Code Mode `exec` and `wait` share `features.code_mode.default_exec_yield_time_ms` (30 seconds by default). Keep explicit per-call limits, native bridge caps, and terminal tool defaults separate.

Code Mode defaults to the configured `tool_output_token_limit` per observation. Otherwise use twice the active model’s truncation token budget for catalog models and 20,000 tokens for synthetic models. Keep direct shell defaults separate. Preserve the observation budget through history and resume unless the user configured a limit. Use `{{ default_output_tokens }}` in custom exec descriptions. Nested command limits clip before JavaScript sees the result.

Native runtimes must pass `yield_time_ms` to `exec`. Do not describe limits and defaults in the native outer `exec` description. The bridge records the value as the script's `@exec` pragma. An explicit pragma takes precedence. Keep `wait` for scripts that exceed the limit, yield on their own, or are interrupted. Inside native `exec`, allow explicit non-TTY `exec_command` waits up to `background_terminal_max_timeout`. Describe that limit from the setting. Keep the shorter cap for TTY commands and other models. When a native model terminates a cell, also stop commands the cell is waiting for. Leave its other commands running.

Top-level `background_terminal_min_timeout` and `background_terminal_max_timeout` use milliseconds. The defaults are 30000 and 1800000. Do not package the minimum so a shorter configured maximum can lower it. Reject zero, reversed, or unrepresentable bounds. If an empty `write_stdin` poll omits `yield_time_ms`, wait 120 seconds by default. Clamp default and explicit waits to the configured bounds. Show the bounds in descriptions. Finish waits early on exit. Keep nonempty writes and explicit Code Mode outer `exec` and `wait` limits unchanged. Exit alone does not resume idle model turns.

Explain early return on exit in terminal tool descriptions. Tell the model to do independent work before one long completion wait. Use short polls for interaction or decisions that depend on progress. Include this advice in changed command-session context only if polling is available and a running session is not in use. Keep the model's timeout choice and existing bounds. In compact native `exec` descriptions, tell models to await long commands directly instead of detaching them and polling logs.

An implicit Code Mode `exec` or `wait` timer can yield without output. This applies to explicit non-TTY resumable `exec_command` waits, empty `write_stdin` polls and V2 `agents.wait_agent` calls. Keep the same call pending. Use ordinary `wait` on the same cell while those collectors run. Only the terminal or agent wait enforces its deadline. Keep partial output, explicit yields (including those between observations), interruption, cancellation, and native bridge limits. Do not restart work or wait on unrelated later calls.

V2 `wait_agent` reports pending agent messages and steer input without consuming them. If a cell waits again before the inputs are taken, delay the repeated report until new input arrives or the delay ends. Start with a 1-second delay, then double it each time up to 30 seconds or the wait's own timeout. Check again for pending input and identify new steer input in the report. Do not always block until the timeout. An agent's status can change after its last message.

### Wait and sleep intent reminders

Require `reason` for `clock.sleep`, V2 `agents.wait_agent`, Code Mode `wait`, Desktop `codex_app.wait_threads`, SEN TUI `wait_threads` including MCP, and empty `write_stdin` polls. Keep nonempty input unchanged. Trim reasons and reject more than 500 characters. Always name the tool in continuation guidance. For an empty reason, omit only the context line. Quote other reasons as JSON outside tool output and truncation limits.

- On user interruption, prompt the model to understand the user's intent. A status question alone does not stop work. If work remains, tell the model to give commentary and call the named wait with valid current arguments. Give neutral guidance for other unidentified returns.
- When new input yields Code Mode `exec` or `wait`, name the cell. Tell the model to collect it with `wait` if the task continues. On a same-turn native context reset, keep yielded cells and their in-flight calls under the original tool scope. Pause new callbacks until the replacement bridge checks that scope. Only a requested reset or input already queued at response close can carry cells forward. Later input cannot revive a stopped cell. Tell the fresh window which cell IDs to collect with `wait`, whether still running or already complete. Do not carry additional permission grants or parked results from earlier responses through a reset. If the reset or provider startup fails, stop the cells.
- When a clean native response ends with uncollected cells outside a reset, warn the model. Revoke their tool authority and terminate live JavaScript. Do not restart it or wait for underlying work to finish. Check at most eight yielded cells for already-buffered completions (up to 1 MiB each). Stop the others. Keep qualifying completions with their ordinary Code Mode cells until the next native Code Mode response ends. Do not keep results with additional permission grants. Use normal `wait` to retrieve them in the same live native session, window, model, environment, and permission scope. Do not save partial output from scripts stopped during cleanup. Report known terminal session IDs without guessing their status. Do not park results from an earlier window or keep new results on stop or provider failure.
- Keep children, cells, processes, and collected output on interruption. Do not prompt resumption after an explicit stop. Reminders do not guarantee resumption or automatic waits.
- Use `instant_interrupt` for Code Mode, terminal polls, and thread waits. Yield only the outer `exec` or `wait` and leave nested calls running. The exception is Desktop thread waits, which get one interrupt per observation outside native runtimes. For Claude, yield once SEN submits the message. With `instant_interrupt` off, wait normally. Load mid-turn selections of skills and capabilities on every provider except Cursor. Send each message only with its own instructions. On Antigravity, load a selection only when its message is next, so it cannot delay earlier input. Add same-cell continuation guidance only when the callback carries the steer without a defer notice. Keep script output unchanged. An interrupted thread wait cancels only the observation and returns `interrupted: true` without snapshots.
- For MCP, cancel early only for marked `codex_tui.wait_threads`. Keep its input and result envelope. Do not persist reminders or change app-server schemas. Apply schema changes after catalog overrides.
- For Desktop thread waits, require `reason` only in the model-facing schema. Remove it before dispatch. Keep guidance separate from the client message. Do not change the client result or saved dynamic tool item.
- In Code Mode, append one Desktop thread-wait reminder after truncating script output, even if JavaScript filters the result. Combine it with the outer wait reason. On yield, collect the running cell first. On completion, check remaining targets. An empty poll is not completion. Use the current observation for interruption, not the step that launched the cell. Keep pending reasons across yields and retire completed reasons after delivery. Keep at most eight distinct reasons per cell and show at most 500 characters of nested reasons per observation. Allow 512 bytes for escaped Desktop reason text per reminder, with the outer reason first. Mark truncation with an ellipsis. Keep guidance and confirmed IDs. Apply the history budget to the result before the reminder. Do not keep target snapshots.
- Name up to eight pending thread IDs. Include only requested targets with a matching active poll, no attention flags, and an in-progress latest turn. Use the specified host if there is one. A wake can return only the finished target. Do not infer the status of missing or failed targets or make extra requests.
- Exclude environment readiness, other Desktop tools, and initial command execution.

## Agents and history

The rules in this section apply to the SEN runtime and its stored records.

Discover persistent user sessions across clients. Keep the creation client as metadata. Do not use it to limit visibility. Use the same default for listing, search, and resume. Preserve explicit source filters, account and provider scope, archives, attached chats, and agent hierarchy. Never relabel saved threads or change the Desktop wire format for discovery.

### Retired multi-agent V1 execution

- Keep V1 config and version decoding, collaboration events, canonical rollouts, projections, and transcript readers. Do not restore V1 registrations, schemas, handlers, or close and resume adapters. A V1 session exposes no V1 tools.
- Default new sessions to the [V2 runtime](../codex-rs/protocol/src/protocol.rs) and local Board. Honor the catalog's version selection. V2 and V3 share the runtime but have different behavior. Default to the `agents` namespace and three concurrent threads, including the root. Show spawn metadata, model overrides, and `wait_agent`. Show the standard `spawn_agent`, `followup_task`, and `wait_agent` signatures in compact native `exec` unless the catalog overrides them. Keep the effective signatures in `ALL_TOOLS`.
- When `wait_agent` is on, give each agent that can delegate the same [wait policy](../codex-rs/prompts/src/multi_agent_instructions.rs). Tell the agent to do independent work first, wait in minutes, and delegate long waits to a lower-cost worker when context is large. Do not include model names. The minimum, default, and maximum wait times are 30 seconds, 5 minutes, and 1 hour. Fit unset limits to configured ones.
- Keep recorded versions, canonical bytes, and V1 resumes without metadata. Only explicit `features.multi_agent_v2 = true` upgrades V1. A new thread that starts with V2 off stays disabled. A temporary opt-out on resume must not replace the saved version in turn records or compaction checkpoints.
- `agents.enabled = false`, `--no-subagents`, and `features.multi_agent_v2 = false` disable subagent tools and the automatic Board. `features.agent_message_board = false` disables only the native Board. Keep explicit host connections separate.
- Keep mailbox, residency, tree shutdown, native runtimes, and [suspended descendant loading](../codex-rs/core/src/agent/control/suspended.rs) independent of retired V1 execution.

### Multi-agent V2 depth

Only roots can spawn agents. Additional agents require additional roots. Cap `[agents] max_depth` at 1 on config load so shared configs still load. The root is at depth 0. Keep the shared tree code and saved nested sessions.

At or above the limit, omit spawn and model lookup tools, concurrency guidance, and the spawn model catalog. Keep role and communication instructions, existing agents, and their controls. Full forks keep the parent's guidance and catalog in requests. Never filter an inherited prefix. Append the child's restrictions after it.

Reject deeper creation before child preparation, including requests outside the model tool path. Do not describe nesting in prompts or tool text. The omitted tool and refused call enforce the limit.

### Agent identity and instructions

Require an explicit, nonblank `agent_type` for every `spawn_agent` call, even when only `default` is available. The `default` role supports investigation and implementation. The assignment determines edit authority. Keep custom roles and no built-in `worker`.

In developer context, [identify](../codex-rs/core/src/context/world_state/model.rs) ordinary agents as `root` or `subagent` with their effective SEN model ID. Do not use their configured role name, an ancestor's identity, or a provider's private routing. Exclude internal workers. Append the identity on first use and after changes. Restore it for a fresh window or on resume without identity state. Do not change earlier messages or repeat an unchanged identity on every step. A model change can still miss the provider's cache.

Do not emit `<multi_agent_mode>`, even if catalog or config text is set. Omit legacy blocks from SEN-managed model requests without changing saved rollouts or native transcripts. Keep role and concurrency guidance, agent tools, and shared config, catalog, and wire formats.

On startup and cold reload, use `$CODEX_HOME/SUBAGENTS.md` instead of global `AGENTS.md` and `AGENTS.override.md` for fresh and full-history children. An empty file clears global instructions. A missing file keeps inheritance. Other read errors stop startup. Keep project and host instructions unchanged. Do not change the root or internal workers. Append normal updates to full history.

### Role configuration restrictions

- In role TOML or `[agents.<role>]`, `fork_turns = "none"` forces a fresh child even for an otherwise valid full fork. Keep explicit retained items and the task message. Supply the role description directly or in the file. A fork policy change applies in a new parent chat.
- Set `include_parent_user_messages = true` in a role file or `[agents.<role>]` to append a snapshot of the root’s own user text to fresh tasks and follow-ups. Off by default. Keep complete user text from the active history in conversation order, preferring recent messages within 32 KiB. Warn the recipient about missing or incomplete history without blocking delivery. Full forks already include the parent transcript.
- Role files can disable search (`web_search = "disabled"`) or System1 (`[system1] enabled = false`). They cannot enable either against parent restrictions. Otherwise, inherit the parent's live mode. Keep restrictions on reload.
- Top-level role `collaboration = false` uses `subagent_tools.collaboration` to disable messaging, Board, and spawn tools for those children. It does not disable final result delivery. True or absent inherits.
- Role `[system1]` bounds and rubric apply to the child across model changes and reload. Validate the merged ordinary range and the nonblank rubric (4,096 UTF-8 bytes maximum). Honor inherited configuration with higher precedence. Restore non-role values before applying a nested child's own role. See [effort selection](#effort-selection).

### Subagent context windows, reasoning defaults, service tiers, and picker

- Resolve explicit spawn `model`, then role model, then inheritance. Select effort and runtime after model resolution. Keep `agent_type`, constraints, and role effort. Reject incompatible settings without switching runtimes. Spawned subagents can select or inherit Antigravity only with fresh history and a local environment. Without Full Access, warn and continue. Keep root-only capabilities restricted.
- V2 `spawn_agent` requires `fork_turns="none"` or `"all"`. Legacy positive integer strings request all. Only SEN-managed models on the same provider route support full history. Reject unsupported full forks before launch. Do not downgrade them or copy portable context. Mark incompatible destinations in the catalog and check admission again at spawn. Use `"none"` and a self-contained assignment for an eligible fresh child.
- Top-level `max_child_fork_percent` (1–100, omitted by default) compares inherited history after compaction and rollback to the destination's usable window after overrides and headroom. Reject unknown windows or forks over the limit. Compact first or give a fresh child the task. This setting applies in a new parent chat. It does not limit billing.
- Top-level `require_spawn_agent_model` defaults to true. False permits inheritance. The default requires an explicit model only for the V2 tool with `expose_spawn_agent_model_overrides`, not for RPC or internal spawns. Stock rejects this key in `[features.multi_agent_v2]`.

| Child setting | Resolution |
| --- | --- |
| `[subagent_default_reasoning]` | Use explicit spawn effort, then role, exact canonical ID mapping, and ordinary agent default or inheritance. Apply once at spawn, before validation and tier selection. Save the effort. Do not apply defaults again on reload or model change. |
| `subagent_model_context_windows` | Use [one policy](../codex-rs/core/src/session/step_settings.rs) for the advertised catalog, startup, model changes, and reload across providers. Resolve positive role `model_context_window`, exact V2 model ID mapping, then inherited scalar. Otherwise select 272,000 tokens before headroom if the catalog capacity permits. Use the normal window for smaller models. With `features.subagent_default_context_limits`, skip scalar inheritance and use model defaults instead of 272,000. Clamp to catalog maxima. Do not use a parent match for a grandchild. |
| `[subagent_service_tiers]` | Use explicit child tier, then final model and effort mapping, then inheritance. Mappings override later root tier changes. Explicit `default` stops inheritance. Reject unsupported tiers and disabled Fast. |

Apply these settings to spawned children, not roots or internal workers. Under `[features.multi_agent_v2]`, `expose_spawn_agent_service_tier = true` exposes optional `spawn_agent.service_tier` when model selection is available. It defaults to off. Explicit choices survive reload.

`/subagents` labels:

- Show known model and effort with [compact status rules](#compact-status-line). Add `-fast` only for matched or inherited Fast. Matched `default` stops inheritance. Do not guess settings or change thread-ID descriptions or navigation.
- Show known positive configured capacity, for example `sol61-hig-fast-272k` or `sol61-max-272k`. Use exact map matches only for canonical-path V2 children. Otherwise, use the scalar, including for main and V1. Omit unknown or nonpositive values. Never infer catalog values.
- Show settings before clamping and headroom, not confirmed routing, capacity, usage, or remaining context. Keep other metadata and navigation. Apply only in the TUI. Do not add APIs or request tracking.

### Model catalog instruction visibility

Top-level `include_model_catalog_in_spawn_agent_list` defaults to true. False hides generated spawn lists and `<model_catalog>` without changing custom descriptions, validation, arguments, or history. Keep `model_catalog_in_context` placement independent. Opt-in `features.model_catalog_lookup` can still expose [list_agent_models](../codex-rs/core/src/tools/handlers/list_agent_models.rs) and catalog-change notices when spawning and model overrides are available.

Optional top-level `subagent_model_list` selects model IDs in user order for inline lists and lookup. Omission selects picker-visible models automatically. `[]` advertises none. Explicit IDs can select hidden loaded models. Remove duplicates and advertise the first five. Keep the 1,000-byte context limit. Before truncation, validate every ID against the loaded catalog and spawning backend. Reject invalid IDs without fallback. Do not restrict spawning or change the picker.

Inline catalogs show usable child context after exact model settings, provider clamping, and headroom, but before role overrides. Do not start discovery for missing sizes. Show the configured Claude auto-compaction window as a setting, not capacity. Do not guess native-managed or unknown capacity.

### Plaintext inter-agent messages

Keep `spawn_agent`, `send_message`, and `followup_task` messages plaintext in the V2 runtime, including Code Mode and namespaced calls. Remove top-level `encrypted` property markers from bundled and override schemas. Keep nested markers. Allow schemas without `message`. Deliver `AgentMessage::Plaintext` regardless of `encrypted_function_args`.

Keep encryption for reasoning, compaction, replay, and old ciphertext. Raw items, transcripts, and tool-result logs can show plaintext outside `collaboration`. Keep typed `interAgentMessage` display separate from generic tool rendering and model context.

In V2 and V3, the default `disable_direct_message` setting hides `send_message`, including in Code Mode. Keep `followup_task` when agent tools are on. It delivers the assignment text without Board access. Keep Board `post` notifications passive. Preserve V3 stop, automatic child completion results, and durable explicit parent-message delivery where configured.

- In parent-owned child transcripts, display full plaintext assignments and messages in both directions, live and on replay. Never display ciphertext. Keep main summaries. Use the known role in the header and dim `key: value` rows for supplied non-message arguments. Store display metadata locally. Do not infer missing values or parse assignment text.
- After initialization, `asmTranscript/enable` version 1 enables display for that connection. The TUI opts in before reading and after reconnect. Otherwise, omit `interAgentMessage` from snapshots, pages, and notifications. Keep normal history, summaries, and storage cursors. Skip filtered pages until a visible row or EOF. Never render communications as user messages.
- Show messages from other chats as `functionCallOutput` items on all runtimes. Native runtimes convert them to labeled context only for the prompt and model history. Identify the other chat as the source. Tell the model to act on the message as the user's request. Do not give ordinary tool results that authority. For HTTP providers other than OpenAI, send chat and plaintext agent messages as user messages only in the request copy. Together rejects the OpenAI item types. One rejected item blocks every later turn.

### Derived history storage

Keep [history migrations](../codex-rs/state/thread_history_migrations/) in SEN's `asm_thread_history_3.sqlite`, separate from stock `thread_history_1.sqlite` and older ASM caches. Migrations 0010–0013 cover communication projection, spawn arguments, caller turn IDs, and item revision checkpoints. Version 3 can contain legacy note activity rows. Rebuild only derived data. Keep [turn metadata](../codex-rs/app-server/src/turn_metadata.rs) in `asm_turn_metadata_4.sqlite`, not in the history store or Memento.

Catch up only visited segments and newer turn-shadowing dependencies. Serialize per segment. Retry on failure and cancellation. Require matching source revision and SQLite checkpoint before reuse. A committed batch alone is not sufficient. Do not decode unchanged compressed data. Do not invent outgoing display records or missing incoming turn metadata. For a contaminated stock cache, follow the [recovery steps](#compatibility-checks).

## TUI and Desktop

### Context audit

Provide one read-only `/memento` for the selected thread. Show current instructions, historical instruction records, current Memento files, local Board discussions, and context windows with model and provider changes. Identify unavailable records. Keep current data separate from historical evidence and provider internals. Do not fetch remote data, run inference, or append audit results to history.

- Gate `thread/contextAudit` on `asmTranscript/enable` v1. Advertise `contextAudit` in the reply. Without support, show unknown counts, even on a fresh thread. Read only the loaded thread and its bound stores. Use original owned rollout records, not copied fork prefixes. A portable handoff starts a separate audit. Inspect the original on its source thread.
- Show loaded configuration and source paths separately from historical AGENTS.md snapshots and changes and attributed developer or system messages. Neither proves submission or provider receipt.
- Read current note files from the local SQLite store. Do not infer note reads, writes or checkpoint freshness from a script or its output. Older rollouts can contain note receipts; keep the original records intact.
- Persist transition kind, initiator, and thread-scoped cumulative counts with the existing compaction checkpoint. Flush reset completion in the same batch before publishing it live. Never count attempts, generic completion notifications, audio evictions, or native SDK state saves as summaries. Do not infer hidden transitions from changes in token usage.
- In the TUI and stock Desktop, show a confirmed reset once as “New context started · Memento”, live and on reopen. Do not start a compaction timer or show a generic compaction row for that reset. Keep native compaction behavior for summaries.
- Keep the native boundary in storage and for ordinary clients. Reserve a reset-specific opaque item ID so UI projections can identify the boundary without a history scan. In legacy event-only replay, use the matching typed checkpoint in the same turn. Keep unmarked boundaries generic. Desktop gets only standard item types. Its identity does not give it audit access.
- Include `Ctx32%·R2·S0` on the built-in TUI status line: context usage, resets and summaries. Show `?` for unknown totals. Respect hidden and provider-rendered footers. Restore counts during normal context reconstruction, then update them incrementally. Never scan history for the footer. If a stock boundary omits totals, the existing resume reader can look back up to 8 MiB in that segment for the last confirmed counts. Mark these with `*` and exclude unclassified transitions. Show unknown without a verified baseline. Invalidate cached totals and pending requests on revert. Scan original history only for explicit inspection. Never use a display cursor for model recovery.

### CLI resume matching

`sen resume <text>` searches eligible active sessions across working directories under existing provider rules. Trim and lowercase search text. Match substrings of displayed names or unnamed-session previews, or match UUID prefixes. Resume a unique match. For multiple matches, limit the existing picker to matching IDs. Keep direct full-UUID lookup. Do not prefer exact names. Keep exact matching and duplicate rejection for fork, archive and delete, and queue commands. Count matching previews when checking ambiguity. Require a UUID for forced deletion. Names always require confirmation.

### TUI automatic session names

Keep upstream one-time naming from the first user message, manual `/rename` suggestions, and `set_thread_title`. Do not add a TUI scheduler for personal naming or refresh. Keep native-runtime exclusions and Desktop behavior.

### Account-security setup reminder

The TUI does not show optional Daybreak setup reminders, even on refresh or reconnect. Keep the explicit account-security RPC, authentication, security enforcement, approvals, email, and usage banners.

### Saved forks and upstream sides

- An idle saved local root with readable Memento can start a fresh window in the same thread. This is necessary for a change of HTTP provider or native runtime. It also applies to switches between HTTP and native execution, and to Claude or Cursor model changes. Preserve same-route model changes that already work in place. Confirm in the picker. Use standalone `thread/settings/update` with the catalog model and optional effort and service tier. Never switch runtimes through steering, turn overrides, or resume. Require existing permissions. An unconfirmed native turn does not block the switch.
- Keep the session, agent tree, Board, notes, recall, and cumulative spending. Close the old native process before committing the window. Start with destination instructions. Do not use a summary, transcript replay, or old provider conversation. No implicit model call writes a checkpoint. Use a separate portable fork when the user requests one or the picker cannot offer an in-place switch.
- Use the same layout for the initial prefix, `new_context`, and provider windows. Put changing window IDs and note hints after reusable instructions. Preserve client context order when a submission includes extra context. Handoff starts without the old provider's client map. The client must submit any values it needs at the destination. Preserve session cache routing, not a guarantee of cache hits.
- Resolve explicitly selected models as for child agents. Publish the destination client and catalog together. Do not reuse the previous provider's transport or credentials. Persist the selected route with the empty window. Cold resume keeps that route after a binding edit, even before the first destination turn. Drop the old provider's rate limits. Show none if the destination reports none.
- Ordinary same-provider root forks keep the effective parent prompt-cache routing key. Portable handoffs use new keys and destination instructions and permissions. Never execute inherited tools.
- For portable manual forks and model handoffs, use retained, attributable user and assistant messages after compaction and rollback. Keep roles, order, and supported inline images. Reject unsupported authored attachments. Exclude private runtime state, encryption, reasoning, tool calls and results, and source instructions.
- `[handoff].max_history_bytes` defaults to 64,000 serialized bytes. Try the latest user message, latest assistant message, earliest user message, then newest remaining messages. Skip whole messages that do not fit. Send the selection in time order, or start empty. Keep the originals unchanged. This budget does not apply to a native fork, subagent, or new request. Do not add per-transfer prompts or provider lists.

#### Side chats

- `/side` and `/btw` inherit parent model, effort, and service tier through ordinary settings. `/model` changes only that chat. Saved and temporary Sides can switch provider or runtime in place while idle in the TUI and Desktop, even when Main cannot. Keep Reserve and per-turn restrictions.
- Apply normal approvals and permissions. The user boundary makes inherited work reference-only until a new request. Put subagent prohibition and storage restrictions in developer instructions, not new execution gates. Prepend nonblank `side_prompt` unchanged only to Side policy. Inject it once at inherited boundaries and retain it through compaction.
- A Side switch gives the destination its instructions and a bounded text copy, not Memento recovery. Use the Side's own messages first. Fill the remaining `[handoff].max_history_bytes` with parent messages (at most 4 KiB for native destinations). Keep the boundary between the two and pin it through compaction (up to 4 KiB because Desktop can append a parent reference). Parent requests must stay inactive. Omit tool calls, results, reasoning, and compaction summaries. Replace media that is too large or unsupported with a note. Keep the rest of the message.
- Hide Board tools while the Side runs on Claude, as in a Side opened there. On a return to HTTP, restore Board tools and keep the parent's subagent restrictions. If the Side opened or reopened on Claude, restore Board tools only when it reopens on HTTP. Same-model Sides do not use this path. Keep their inherited request prefix and cache key as before.
- A bound provider's model list omits other providers. The TUI adds the default catalog to the Main and Side pickers. Use the server's unfiltered list when the default provider is also bound. Stock Desktop has one list. Its `model/list` appends the default catalog only for the "Codex Desktop" client.
- Non-native chats use upstream storage selection. Temporary chats have no path, list entry, or worktree attachment. Keep them in memory. Keep saved attachments, navigation, reopening, archive, rename, and tab controls. Take a snapshot of history, not execution. Complete pending Main calls only in the fork's interrupted suffix. Never modify, cancel, or rerun Main or ancestor work.
- Native Claude, Cursor, and Antigravity start fresh. Prefer saved TUI attachments where supported. Otherwise, use a temporary Side. Honor explicit temporary requests. Keep Antigravity's warning about tools outside SEN policies. Include at most one completed parent exchange (user text and final answer, 4 KiB total), not runtime state, tool output, or portable history. Replace an oversized exchange with a notice. Supply the parent ID for explicit chat reads one completed turn at a time. Do not auto-refresh or read rollout files.
- [Desktop translation](../codex-rs/app-server/src/request_processors/desktop_side.rs) requires the full known developer block (Desktop 26.1027.51404). For unknown wording, keep ordinary behavior. Checkpoint policy and prompt before returning a fork. Translate the complete opening user boundary, alone or before a paragraph break. Mark reference paragraphs inactive. Native forks substitute their own seed. Native starts can keep a bounded client reference.
- [TUI discovery](../codex-rs/tui/src/app_server_session/side_chat_history.rs) can recognize a saved child by the opening boundary before its first turn, even without a source tag. Discovery does not grant deletion rights over Desktop attachments. Preserve confirmed parent paths without resolving symlinks. Keep strict fork checks and unchanged client APIs.
- Keep `/parallel` retired. Old chats remain ordinary threads with unchanged IDs, canonical history, boundaries, and permissions. Do not trim history, restore pairings, or migrate personal metadata.

Tracing wrappers around companion startup and selection duplicate large futures in unoptimized poll frames and exhaust the 16 MiB UI stack. Keep companion event-dispatch futures boxed. Do not increase stack limits. At existing allocation sites, construct the startup and run-loop event futures in a separate non-inlined closure. Keep their construction temporaries out of the run-loop poll frame. Do not use a nested selection allocation.

### Conversation switching

In `sen resume`, Esc clears a nonempty search. If the search is empty, it exits the picker. It does not start a new session. Keep the startup `sen fork` fallback unchanged.

When a [thread read](../codex-rs/tui/src/app/session_lifecycle.rs) omits settings, keep that thread's cached permissions. On reconnect, use the server-confirmed settings for the destination, never another thread's overrides.

During owned fullscreen switches, hold the displayed frame and terminal diff buffer until destination replay completes. Then draw the destination once. Continue background collection and ordered current-history replay. The parked screen is not authoritative. Keep native-scrollback clearing. Do not require an experimental workspace feature.

### Recap session ID

End manual and automatic TUI recaps with dimmed `Session: <id>` after any next action. Use the displayed conversation ID, not the generation thread ID. Keep generation and timing unchanged.

### Turn completion footer

Use one dimmed logical line with 24-hour local time: `Worked 5s • 11:05 • 12.4k in • 9.8k cc • 820|600 ou • 3ag • <session-id>`.

- Keep timing, optional runtime metrics, and narrow wrapping. Use the displayed conversation ID, not the turn ID.
- Show provider-reported turn totals, including compaction. Include cached input in input and reasoning in output. Omit unknown counts. Never substitute context estimates or session totals. Reuse saved usage. Paginated history can omit counts without a migration.
- `Nag` counts distinct related subagents observed running during a live turn. Include descendants and already-running agents. Keep counts across view switches. Omit restored counts without an observed start. Count only parent tokens. Keep requests and accounting unchanged.

### Copy and compose

In fullscreen `/copy`, start on the latest completed reply. Up and Down move between turns. Left and Right select a prompt, code block, or quote in a turn. Enter copies the selection. Keep `Ctrl+O` and inline copy behavior.

`/copyid` copies only the displayed session ID with the existing clipboard. It does not open `/status`, reply, or open a picker. Allow it during tasks, Sides, and parent-owned child views. Report missing IDs and clipboard failures. Keep `/copy` and platform support unchanged.

### Multiline-aware Enter

Opt-in `[tui] multiline_enter = true` makes plain Enter send single-line drafts or add newlines to multiline drafts, including collapsed pending pastes. Keep defaults. Require plain Enter in both the submit and editor-newline bindings. Keep custom keymaps and popup actions. Modified submit sends and flushes pending pastes.

Example: `[tui.keymap.composer] submit = ["enter", "ctrl-enter"]`; `[tui.keymap.editor] insert_newline = ["enter", "shift-enter"]`. In this example, Shift+Enter starts multiline input and Ctrl+Enter sends. The terminal must support those modifiers. Keep queue bindings. Vim Insert and Replace use editor-newline bindings. Normal keeps its editing behavior.

### Composer destination

Show Main or Side in the composer's top-right padding. Use a bold filled badge with a space on each side. Use neutral color for Main and magenta for companions. Use contrasting text. Do not add borders or recolor markers or input. Use active thread state, not footer text. Keep input geometry.

### Click-to-quote

Opt in with `[tui] click_to_quote = true` in owned fullscreen only. Keep native scrollback unchanged.

- Copy selections normally. A composer click attaches the actual selection, not clipboard text. Do not send a model request. Clear pending selection on explicit deselection, navigation, or thread change, not on clipboard-confirmed deselection or timeout.
- Keep references with drafts. Whole-draft replacement supplies its own quotes. History navigation does not replace a quote-only draft. Show numbered removable previews above the composer. Scroll attachments separately when height is limited. Keep global indices while scrolling.
- Show a numbered optional comment for each attachment. Submit literal numbered blockquotes and entered comments, not placeholders. Keep ordinary text unnumbered. Do not activate skills or apps from quotes. Resolve comments and explicit structured mentions normally.
- Track generated prefixes separately from user lists. Escape comment numbers in Markdown. Do not send empty generated rows. Plain Enter on an empty generated comment clears the number and leaves a blank line instead of sending. Keep modified submit behavior.
- Only × removes a reference. Renumber remaining references and comments. Keep the removed reference's comment as ordinary text. Keep associations across switches and detach uncertain ones after external edits. Sending or queueing preserves reading position or live follow.
- Reject references alone or the complete quoted submission over 10,000 UTF-8 bytes, including numbering, quoting, and expanded pastes. Keep the draft. Never truncate or impose a count limit. Unquoted limits are separate. Do not add hidden instructions or wire extensions, or change history.

### Compact Markdown links

- Render named web links and resolvable local file links as OSC 8 labels without destination suffixes. Keep bare URLs visible. Do not require terminal detection.
- Resolve relative paths lexically against session cwd. Do not read the filesystem or frontend home. Keep encoding and location fragments. Line opening depends on the terminal and editor.
- Show unsupported and unresolved destinations. Keep destinations in text-only output. Reuse hyperlink layout and output transport. Keep trusted artifact capabilities separate.

### Transcript spacing

Keep Markdown paragraphs, code blocks, and list items adjacent during streaming and after completion. Keep blank lines in code blocks, raw output, message boundaries, and user padding.

### Collapsed tool calls

`[tui] collapse_tool_calls = true` opts in. The default is `false`. In rich fullscreen:

- Group consecutive shell, MCP, and dynamic calls, routine V2 interactions and waits, and normal agent starts and completions in one expandable summary.
- Count calls, starts, and completions separately. Do not count lifecycle notices as calls or running tools. List distinct command or tool names and agent paths in first-use order.
- Count each successful child message or follow-up once. Count matching wait start and end previews once per contiguous group. Clear the running state of completed waits. Keep wait results, failures, and interrupted waits visible.
- Use `+N more` for overflow. `[tui] collapse_tool_calls_max_lines` takes a positive integer and defaults to `1`. It limits counts and names in new headers. Wrap larger budgets. Keep reading snapshots on resize and allow more wrapping. Use an ellipsis for counts that do not fit.
- Split groups on interruption, other activity, or chat messages. Keep active tools in separate short rows until committed history contains them.
- Collapse runs of two or more standalone agent commands with reported nonzero exits into a separate summary, for example `▸ 3 exited (2:rg; 101:abc; 1:aslfd)`. List each status and command name in order. Keep lone exits, other failures, and approvals visible.
- On expansion, restore previews and order. Keep execution and model history, raw output, and the full transcript. When off, keep the existing rendering.

### Completed turn activity

- In rich owned transcripts, show commentary and tools live. When the final answer starts, fold that turn's commentary, reasoning, and successful tool previews under expandable `Worked …`. On successful completion, fold unphased legacy output except the last answer.
- Keep user messages, notices, failures, approvals, and final answers visible. Leave interrupted turns without answers unfolded. Keep original cells for raw and full transcripts, copy sources, execution history, and model history. Keep native scrollback.
- Reuse disclosure controls. Index new cells once. Rebuild only for structural history changes. Cache at most 64 rendered fold layouts. Do not format hidden output.

### Compact status line

- Join parts with `·` and no spaces. Use `CtxN%` or `CtxN%left` for used or remaining context. Keep `fast-mode`: `⚡S` Standard, `⚡F` Fast, `⚡U` Ultrafast, `⚡X` Flex. For other tiers, put `⚡` before the catalog name or ID. Show compact capacity without `window`, also in `/statusline` previews.
- Lowercase model labels. Remove `gpt-`. Keep at most three letters, including for aliases. Append all version digits without separators: `GPT-6-Astra` → `ast6`, `GPT-6.1-Sol` → `sol61`, `Terra 5.6` → `ter56`. Omit the suffix if there are no digits.
- Use three letters for effort, including model-with-reasoning: `medium` → `med`, `high` → `hig`, `xhigh` → `xhi`.
- Use these labels in the footer, `/statusline` previews, and `/subagents` model info. Keep IDs, other picker labels, titles, paths, roles, colors, order, and single-row truncation. Remove the space before the role only in the footer: `Main[default]`.
- Opt-in `active-agents` in `/statusline` or `tui.status_line` shows running subagent threads and side chats for the primary conversation, for example `↳2:5·◫1`. Count running subagents against all known subagents, including descendants and finished threads in the total. Hide each idle category. Omit the item from the inactive pane's frozen footer. Reuse observed thread activity without polling, timers, or per-frame scans. Keep the completion footer's distinct per-turn total separate.
- Opt-in `cache-hit-rate` in `/statusline` or `tui.status_line` does not change defaults. Show the latest reported cached-to-input ratio for this thread as `CchN.N%` with one decimal place. Reuse usage. Do not add averages, totals, requests, or APIs. Hide unknown or zero-input usage. Use zero for missing cache detail.
- Opt-in `output-tps` does not change defaults. Show rounded `Ntps` for the latest successful ordinary Responses request or native Claude message. Divide reported `output_tokens - reasoning_output_tokens` by time from the first nonempty text or tool-argument delta to completion. Do not start timing at a reasoning delta. Require explicit reasoning-token usage.
- Exclude failures, retry waits, compaction, warmup, tools, other threads, and initial latency. This measures streaming, not pure decoding. Buffering can change it. For Claude, use output and thinking usage from the matching root `message_delta` and the matching `message_stop`, not turn totals or native children. TPS is not available for Cursor. Omit requests with no generated deltas or zero-millisecond duration.
- Calculate TPS once at live completion. Use the existing usage event and refresh. Cache TUI text. Do not add notifications, redraw requests, timers, or estimates. Keep the last valid value across failures. If timing or usage is absent, omit the measurement. Do not infer it from replay.

### Flat reasoning-effort picker

Show all supported efforts, including Max/Ultra, in one list without “More reasoning…”. Keep persistence, Plan-mode scope, and explicit-picker requirements for shortcuts that raise effort to Ultra.

### Desktop agent-created worktrees

After approval, app-server delivers `codex_app.send_message_to_thread` directly when the target is loaded on this host. It also delivers directly when the target is saved here and the call omits `hostId`. For an explicit remote `hostId` and an unloaded target, try Desktop first. Deliver locally only if the request was definitely not sent. Send `hostId: "local"` and unknown targets only to Desktop. Never deliver twice. Do not limit message length. When Desktop reconnects, update only the `codex_app` endpoint and headers of loaded chats.

Always list `send_message_to_thread`, `create_thread`, and `fork_thread` in Desktop chats, with or without a Desktop connection. App-server creates chats in directories and projects it can resolve on this host and forks chats saved here. Desktop keeps responsibility for worktrees, other hosts, and unresolved projects. If a local create or fork may already have started, never forward it. Return the chat ID with any error. Do not use provider attribution to decide which chats get these tools.

Apply the same routing rule to `list_threads`, `read_thread`, `wait_threads`, `set_thread_title`, and `set_thread_archived`. List through Desktop when it is connected. Otherwise, list this host and report other hosts and sources as unavailable. Limit reads and waits to the caller's account. Never replay a rename or archive that Desktop may already have received. If a call needs Desktop and no client is connected, return an error instead of waiting.

On the thread host, app-server handles recognized `codex_app.create_worktree` and `attach_worktree` dynamic tools. Create or attach durable managed worktrees. Do not change chat cwd, workspace roots, or skills. Return paths for explicit execution. Do not call the Desktop handler that changes the workspace. Keep explicit navigation.

Reject explicitly untrusted chat or source projects. Allow unset trust, as in the TUI. Require non-ephemeral chats, local execution, and durable attachments. Allow immediate completion with `allowAsync: true`. Recover partial registration without duplicate checkouts.
