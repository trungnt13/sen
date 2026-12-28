# SEN repository instructions

Read the [porting guide](docs/porting-from-codex.md) first. Ask before changing SEN's purpose.

[Validation](#choose-the-next-validation-step) · [Delivery](#delivery) · [Rust](#rust)

## Principles
SEN is an opinionated agent runtime. Optimize for my actual workflows, not hypothetical users, enterprise requirements or upstream parity. It follows principles of "free-hand" and bitter lessons in agent harness.

- Keep what matters. Aggressively remove what does not. Push capability through simplicity, not complexity.
- Do one thing and do it well. Maintain one implementation per capability. Evaluate alternatives continuously, migrate completely and delete the old.
- Prefer strong defaults over configuration, reuse over reinvention and deterministic mechanisms over repeated model instructions.
- Optimize in strict order: 1) RSS, 2) binary size, 3) latency, 4) durability.
- Live model requets with representative end-to-end workloads, especially concurrent sessions and agents.
- Treat context as a scarce resource. Preserve cached prefixes, strictly progressive disclousure, event-driven execution, minimize round trips and polling.
- Keep core capabilities independent of providers, clients and hosted services.
- Adopt upstream improvements on their merits. Preserve SEN's purpose rather than following upstream by default.

### Architectural commitments
- Code Mode Only for tool execution.
- Memento (Notes and Recall) instead of context summarization.
- Multi-agent V2, with no parallel legacy implementation.
- Full Access by default, respecting explicit restrictions.
- Local-first state, owner visibility and no unsolicited telemetry.
- Platforms: Linux x86-64 v3 and Apple Silicon (optional).

## Transparency and information ownership

**Let the owner inspect SEN data, decisions, actions, state and history.** You can collapse details, but do not hide records. Report gaps, limits and uncertainty. Never invent evidence.

Keep personal and local data in the authorized environment. Owner access does not permit external disclosure. Never commit credentials or personal history.

## Start or resume

1. Before edits and after resume, check status, branches and worktrees. Check Git and sessions for concurrent work.
2. Use one `codex/` branch and one staging owner per checkout. Prefer `python3 scripts/dev-worktree.py acquire codex/<task>`. If `CODEX_THREAD_ID` is unset, specify `--owner <id>`.
3. Use a separate `--slot <name>` for each task. Coordinate shared edits. Never remove another owner's lease.
4. Keep the checkout and lease through validation and PR review. Get approval before you commit or stash unrelated changes. Verify restoration before you delete an approved stash.

Keep changes small. Preserve published history. Resolve mechanical conflicts. Inspect other conflicts and recommend a solution before you ask.

Save important work before a provider or runtime switch. There is no automatic checkpoint. Use recall for recovery. Keep personal session naming and refresh rules in global `AGENTS.md`, not a TUI scheduler.

## Choose the next validation step

| Required evidence                        | First action                                                                |
|------------------------------------------|-----------------------------------------------------------------------------|
| CLI and host for a live check or handoff | Run `just build-dev` directly. Correct compile errors and repeat the build. |
| Early diagnostics or separate coverage   | Run `just check -p <crate>` with the required options.                      |
| A focused test                           | Run the test directly.                                                      |
| Prose only                               | Check wording, links and anchors. Run `git diff --check`. Do not run Cargo. |

Only the checkout lease owner runs Cargo. Check disk space first. Run all explicitly requested checks. Omit an optional check only if another required command covers its targets, features, profile and platform. For example, `just build-dev` covers the TUI library, not the `codex-tui` or `md-events` binaries.

A recent check can trigger a build warning. A lock or previous success does not validate new edits.

### Validate narrowly

Run checks locally. Use hosted CI only for final checks before merge. Do not start, retry or wait for hosted CI during PR iteration. For upstream rebases, skip inference and hosted CI unless requested. If no local Apple Silicon Mac is available, report the missing macOS checks.

Check inputs, conflicts and fork interactions. Trace affected APIs, raw events (including experimental `rawResponseItem/*`), CLI arguments, configuration and saved sessions.

- **Code:** Run `just fmt --files <paths>`, including Rust child modules. Use `--` before leading hyphens. Reserve `just fmt --rust` for broader changes. For large Rust changes, scope `just fix -p <crate>` to affected crates. Run [generators](#generated-files-and-build-inputs) again after conflicts or if uncertain.
- **Scripts and workflows:** Exercise each changed script on a small case. Run `actionlint` on changed workflows. Build only for affected packaging or approved experiments.
- **Runtime, UI or bundled data:** Pass a live check with the verified CLI and Code Mode host before PR review. Skip inference for tools without runtime effects.
- **[Shared configuration](docs/porting-from-codex.md#shared-config-compatibility):** Use separate private `CODEX_HOME` directories. Verify SEN applies the setting and stock `config/read` returns a non-default file value. Startup alone proves neither.
- **Shared history, caches or protocols:** Apply the [compatibility checks](#shared-compatibility-gate).

Reuse evidence only if source, generated files, dependencies, toolchain, features, flags and binary origin still match. If a base or version change affects inputs, rebuild the pair and repeat affected checks before merge. Never copy fingerprints to simulate a current build.

### Tool budgets

Measure serialized Code Mode Only tools, including Responses Lite `additional_tools`. Use o200k on the read-only Linux Terra 6.1 CLI with agents, Memento and no connectors. Count decoded nested text and compact wire JSON for direct tools and namespaces. [Budgets](docs/porting-from-codex.md#defer-built-ins-in-code-mode-only) overlap. Never truncate contracts. Compare total cost, success and retrieval-only rounds separately.

### System1 evaluations

Use the [Harbor runner](evals/system1/README.md) and [shared infrastructure](evals/infra/) only on request. Vary one factor. Keep the five [tasks](evals/system1/tasks/) separate from the [harness](evals/harness/README.md), `golden` and [Fixed Medium](evals/harness/fixed-medium.toml). The `private` group means SEN tasks. Use `--check` without model calls. Exclude live matrices from routine checks and CI.

Compare profiles such as [SEN Optimized](evals/harness/sen-optimized.toml) with `--configs`, one binary and one model. Use [API keys or Codex login](evals/harness/README.md#authentication). Prepare images online with `--prepare`. Check controls and grade offline. Permit only inference and Decisions endpoints. Keep credentials and results private and outside Git. Use [V8](evals/v8/README.md) for host measurements and [Footprint](evals/footprint/README.md) for package memory and latency.

### Shared compatibility gate

Apply [compatibility limits](docs/porting-from-codex.md#shared-compatibility-gate) to each sync, even without conflicts, and to saved-cache or wire changes. This does not authorize extra tests or paid matrices.

1. Identify all writers and readers, including stock clients. Trace caches, migrations, serialization, app-server responses, raw events and live notifications. For mandatory handshakes, inspect clients, fixtures and reconnects.
2. Verify default behavior. If affected, run clients with and without opt-in concurrently.
3. Before resume or cache warmup, check timeline, search, turn and item reads in separate private homes. Include new history from changed writers. Give a bounded sample to an independent supported stock reader.
4. Check read, resume, warm reuse, paging directions, hidden-only rows and cursors. Verify voice separately. Resume does not prove cold reads, replay or rendering.
5. Record backend and client executables, versions, hashes, hosts and `CODEX_HOME`. Identify unchecked platforms and readers. A launcher version does not identify the backend. Provider calls and package checks do not prove interoperability.

Stop for missing evidence or open findings. Apply only the documented legacy resume and stock cold-history exceptions. For the latter, verify exact SEN cold reads, stock resume and warm reopen. Verify that original rollout bytes did not change. Report the limitation, not a pass. No new approval is necessary if these checks pass. Ask if behavior changes or evidence is incomplete.

For stock cache contamination by old ASM writers, recover manually. Verify reader, host, version, hash and home. Stop all writers. Back up the database and WAL/SHM. Isolate and rebuild only that cache. Preserve history and shared state. Never reuse the old writer there.

Check V1 producers separately from readers: `multi_agent_v1`, `create_spawn_agent_tool_v1`, `SpawnConfigVersion`, `spawn_agent_with_source`, `close_agent` and `resume_agent`. Check plaintext messages for `with_encrypted`, schema markers and `AgentMessage::Encrypted` producers.

## Delivery

### Push permissions

- An implementation request permits task-branch commits, pushes and PRs. Do not work directly on `main`. Get explicit approval to merge. An explicit upstream rebase request permits the sync PR merge after the required checks.
- Verify remotes and fork history before you push. Push explicit refs with `--no-follow-tags`. Never push all tags.
- Within the approved scope, you can use `--force-with-lease` on fork branches, including `main`. First fetch and preserve remote-only work, including release workflow commits. Specify the inspected tip in the lease. Investigate a failed lease before you retry.
- Get separate approval for plain `--force`, tag moves, discarded work, releases, publication, installation and restarts. Use authorized access for remote updates.

### Commit, open a PR, report

1. The lead owns all work and validation. Refresh the base before branch updates and merge. Preserve concurrent edits. Stage only completed changes. Inspect the staged diff.
2. Use `Trung Ngo <1390402+trungnt13@users.noreply.github.com>`. Check `git var GIT_AUTHOR_IDENT` and `git var GIT_COMMITTER_IDENT`. Ask before you rewrite published history solely for attribution.
3. Disable automatic attribution. Exclude AI credits, co-author trailers, generated-by lines and session links from commits and PR/MR text. Check delegated and published work. Keep required notices. Discuss attribution only on request.
4. Commit, push and open a review-ready PR against `main`. If blocked, commit finished work. Separate blockers from pending work. Keep logs private. Explain checks before builds. Specify which legacy sessions can fail and why.
5. Report branch, commit, push status, PR URL, checks, omissions and gaps together. Verify CI before you report a pass. Complete authorized merges and cleanup before you report integration.

Check affected packages separately. Limit postmerge CI to targeted checks. Report existing failures separately. Get approval for paid larger runners or other inherited workflow changes. Verify releases separately.

### Post-merge cleanup

1. Confirm the merge and verify the content on local `main`, including squash or rebase results. PR closure alone does not authorize removal.
2. Inspect status, leases, worktrees, processes and artifacts, including delegated work. Keep private evidence, logs, rollouts and source and binary identities. Keep failures until diagnosis and binaries for rollback, deployment, release, handoff or active use.
3. Stop only verified task processes. Remove disposable outputs, test homes, scratch files and temporary services. Preserve user state, packages, shared or warm caches, reusable SSH setup and uncertain resources. Do not use broad globs or blanket `cargo clean`. Get approval for account removal, deployment or shared-server restarts.
4. After each sync or release, remove its disposable artifacts and volumes on `/media/data`. First save evidence and verified binaries elsewhere. Verify ownership, backing file, completed checks, locks and absence of consumers. Never remove another task's storage.
5. When clean local `main` contains the branch tip, run `python3 scripts/dev-worktree.py release codex/<task>` with the original slot and owner. Keep reusable detached checkouts. Archive idle app-managed trees with the app tool. Remove other task trees only if no uncommitted, untracked, ignored or retained files remain.
6. Delete PR-only branches only after you verify integration and exclude remaining owners, consumers and unique work. Never bypass release checks or force deletion. Verify and report removals, leases, retained artifacts and blockers.

## Rust

Rust code is in `codex-rs`. Crate names start with `codex-`.

- Never add or change code related to `CODEX_SANDBOX_NETWORK_DISABLED_ENV_VAR` or `CODEX_SANDBOX_ENV_VAR`.
- Put variables directly in `format!` strings. Combine nested `if` statements when possible. Use method references instead of redundant closures.
- Prefer exhaustive `match` statements to wildcard arms.
- Keep modules private. Export only necessary APIs.
- Replace unclear boolean and `Option` parameters with enums, named methods or newtypes.
- Put an exact `/*param_name*/` comment before positional `None`, boolean and numeric literals. Omit it for a single non-self argument if the method and parameter names match. Comment on strings and characters only for clarity. Run `just argument-comment-lint` only when applicable.
- Document the purpose of each new trait and how to implement it.
- Prefer native trait methods that return `impl Future<Output = T> + Send`. Avoid `#[async_trait]` and `#[allow(async_fn_in_trait)]`. Implementations can use `async fn` if they meet the contract.
- Do not extract small helpers for a single call.
- Put `#[tracing::instrument(...)]` on async function definitions, not on futures at call sites. First check the callee and its immediate implementation for existing instrumentation.
- For MCP tool changes and calls, use the abstractions in `codex-rs/codex-mcp/src/connection_manager.rs`. Avoid changes to unrelated layers.
- Append to model history without rewriting it. Let incremental request checks determine session reuse.
- Do not instrument `start_companion_conversation` or `select_agent_thread_and_discard_side`. See [stack limits](docs/porting-from-codex.md#side-chats).

### Structure and change size

- Before you add a concept to `codex-core`, consider an existing crate or a new crate.
- Aim for fewer than 500 lines per module, excluding tests. Above about 800 lines, put new functions in another module. Document any necessary exception.
- Keep `app.rs`, `chatwidget.rs` and the `bottom_pane` composer, footer and module files for coordination. Add only trivial standalone methods to `chatwidget.rs`.
- Move related tests and documentation for modules and types with the code.

### Generated files and build inputs

| Change                                                                          | Required action                                                                                                           |
|---------------------------------------------------------------------------------|---------------------------------------------------------------------------------------------------------------------------|
| `ConfigToml` or a nested configuration type                                     | Run `just write-config-schema`. Include `codex-rs/core/config.schema.json`.                                               |
| Rust dependencies in `Cargo.toml` or `Cargo.lock`                               | Run `just bazel-lock-update` from the repository root. Include `MODULE.bazel.lock`.                                       |
| Compile-time reads such as `include_str!`, `include_bytes!` or `sqlx::migrate!` | Update `compile_data`, `build_script_data` or test data in the crate's `BUILD.bazel`. Cargo does not verify Bazel inputs. |
| App-server API shape                                                            | Run `just write-app-server-schema`. Also use `--experimental` for affected experimental fixtures.                         |

## Test conventions

Run tests only on explicit request, to repair existing test cases or to update affected snapshots. Add tests or coverage only on explicit request. For agent tests, prefer integration tests of user-visible behavior.

Keep checks for retained behavior. Change existing cases only for compilation or required output. Remove only tests and exclusive snapshots for features that you intentionally remove. Delete unused helpers. Never weaken checks to hide regressions or avoid mocks.

- Reuse existing helpers. Avoid tests of static values, negative tests of removed logic and individual experimental markers.
- Compare complete objects with `pretty_assertions::assert_eq` instead of separate field assertions.
- Pass flags or dependencies to tests. Avoid changes to the process environment.
- Put new test modules in sibling `*_tests.rs` files. Use explicit `#[path = "..._tests.rs"]` attributes. Do not move existing inline modules only to meet this convention.
- Keep test helpers out of production code.

### UI snapshots

1. Generate snapshots with focused tests. Do not run the full TUI suite by default.
2. From the repository root, run `cargo insta pending-snapshots --manifest-path codex-rs/tui/Cargo.toml`. Read the applicable `*.snap.new` files or use `cargo insta show`.
3. Accept only intended changes after review. Use `cargo insta accept --manifest-path codex-rs/tui/Cargo.toml --snapshot <snapshot>`. Omit `--snapshot` only if all pending changes in the crate are correct.

### Binaries and fixtures

Use `codex_utils_cargo_bin::cargo_bin` for first-party test binaries. Do not use `assert_cmd::Command::cargo_bin` or `escargot`. Use `codex_utils_cargo_bin::find_resource!` for fixtures instead of `env!("CARGO_MANIFEST_DIR")`. This supports Cargo and Bazel runfiles after directory changes.

### Core integration tests

- Use `core_test_support::responses` and `TestCodexBuilder::build_with_auto_env()` by default.
- Keep the `ResponseMock` from `mount_sse*`. Verify outbound `/responses` requests with `single_request()` or `requests()`. Use `ResponsesRequest` helpers instead of manual JSON inspection.
- Build SSE payloads with `ev_*` constructors and `sse(...)`.
- Prefer `wait_for_event` to `wait_for_event_with_timeout`. Prefer `mount_sse_once` for single responses.

### App-server integration tests

Use the public JSON-RPC API. By default, use `TestAppServer::builder().build()` and `send_thread_start_request_with_auto_env()`. Use the same response mocks as for Core.

### Benchmarks

Use `divan` for new benchmarks. Run requested benchmarks with `cargo bench -p <crate> --bench <target>`. Run `just bench` or `just bench-smoke` only on explicit request.

## TUI code

Follow [TUI styles](codex-rs/tui/styles.md) and applicable nested `AGENTS.md` files.

- Prefer ratatui `Stylize` methods such as `.dim()`, `.bold()` and `.cyan()` to manual `Style` construction. Combine methods for clarity.
- Use `"text".into()` for plain spans and `vec![…].into()` for lines when the type is clear. Otherwise use `Span::from` or `Line::from`.
- For computed styles, use `Span::styled` or `.set_style()`. Use the default foreground instead of a fixed white color.
- Keep equivalent local forms. Never add types only for `.into()`. Prefer fewer lines after formatting.
- Wrap plain text with `textwrap::wrap`. For ratatui lines, use `word_wrap_line` or `word_wrap_lines` in `tui/src/wrapping.rs`.
- Set both indents with `RtOptions`. Use `line_utils::prefix_lines` to add prefixes to lists of lines.

## App-server protocol

Apply these rules especially to `app-server-protocol/src/protocol/common.rs` and `app-server-protocol/src/protocol/v2/`.

- Add APIs only to v2. Name payloads `*Params`, `*Response` and `*Notification`.
- Use singular `<resource>/<method>` names, such as `thread/read`.
- Use camelCase for wire fields and enum strings. Use snake_case for configuration RPC payloads. Keep explicit compatibility exceptions.
- Set `#[ts(export_to = "v2/")]` on v2 request, response and notification types.
- Serialize `None` fields in v2. For requests without parameters, you can use `params: Option<()>` with `#[ts(type = "undefined")]` and `#[serde(skip_serializing_if = "Option::is_none")]`.
- Match explicit serde and TypeScript field and variant names. Tag unions with `#[serde(tag = "type", ...)]` and `#[ts(tag = "type", ...)]`.
- Use `String` for public IDs. Parse UUIDs internally.
- Use integer Unix seconds (`i64`) for timestamps. Name them `*_at`.
- Mark experimental items with `#[experimental("method/or/field")]`. Derive `ExperimentalApi` for field-level controls. Set `inspect_params: true` when only some fields are experimental.

### Request fields and pagination

- Use `#[ts(optional = nullable)]` for optional fields only in client-to-server `*Params` types.
- Use `Option<...>` for optional collections with this annotation. Do not use `#[serde(default)]` or skip fields.
- If an absent boolean means false, use `bool` with `#[serde(default, skip_serializing_if = "std::ops::Not::not")]` instead of `Option<bool>`.
- Use cursor pagination for new list methods. Accept `cursor: Option<String>` and `limit: Option<u32>`. Return `data: Vec<...>` and `next_cursor: Option<String>`.

## Python and documentation

Use Python 3. Do not add Python 2 compatibility or `__future__` imports. Check `requires-python` in the nearest `pyproject.toml` for minimum version support.

Keep SEN differences in the porting guide. You can put app-server API documentation in `docs/`. Exclude general user and product guides.
