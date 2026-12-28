# Model Providers and Model Resolution in SEN

SEN is designed so you can run extra model providers and native runtimes alongside the core OpenAI provider without duplicating endpoint configuration, model metadata, or picker definitions.

To keep those concerns decoupled, SEN separates model setup into **three configuration concerns** and **one derived view**:

| User question | Ownership |
| :--- | :--- |
| Where do requests go, and how do I authenticate? | **Provider** (`[model_providers.<id>]`, or a `NativeRuntime` prefix). Multiple models can share one connection. |
| What can this model do? | **Catalog** (`ModelInfo`). Owns capabilities, context limits, reasoning levels, tool mode, and prompt metadata. |
| Which provider should handle this model? | **Route** (`[external_models."<canonical-slug>"]`, optional). Binds a canonical model ID to a provider ID. |
| Should I see it in the picker? | **Derived view** (`ModelPreset`), with an optional `[model_picker_visibility]` preference. Hiding a model does not disable explicit selection or resume; showing it does not grant access (see [catalog-bound routing](#catalog-bound-model-providers)). |

## Why routes stay separate from metadata

Keeping `[external_models]` routing-only prevents duplicating endpoint or capability facts. If a `lab` provider is already configured and its catalog describes `lab-model-v2`, bind the model to that provider with one route entry:

```toml
[model_providers.lab]
name = "Lab Gateway"
base_url = "https://lab.example.com/v1"
model_catalog_url = "https://lab.example.com/models"
env_key = "LAB_API_KEY"
wire_api = "responses"

[external_models."lab-model-v2"]
model_provider = "lab"
```

Binding `lab-model-v2` does not duplicate endpoint config, copy context-window metadata, or create a separate catalog row. Conversely, updating a model's metadata in the catalog cannot silently redirect existing threads to another provider.

## Example `config.toml` (base case, extensions, and rejected edge cases)

```toml
# =============================================================================
# 1. BASE CASE (OpenAI + shipped Fireworks / Together AI / Gemini / Claude / Cursor / Antigravity)
# =============================================================================
# Nothing below is required for defaults.
# - Built-in `openai` keeps the active ChatGPT or API-key login.
# - Opt into `openai-api` with `codex -c 'model_provider="openai-api"'`.
#   Set OPENAI_API_KEY in the app-server environment; the saved login is unchanged.
# - Fireworks (DeepSeek V4.1 Flash, GLM 5.3, Inkling 2 Mini) works by setting FIREWORKS_API_KEY.
# - Together AI works by setting TOGETHER_API_KEY, e.g. for zai-org/GLM-5.3-Flash.
# - Gemini (gemini-4-neon) works by setting GEMINI_API_KEY.
# - Claude Code and Antigravity use their official CLIs; Cursor Agent uses the Cursor SDK.
#
# Select models by exact catalog ID:
model = "gpt-6.2-sol"          # or e.g. "accounts/fireworks/models/glm-5p3", "claude-code/opus-5-6"

# Optional (note: global — see "Using extra providers alongside OpenAI" below):
# Uses a local JSON file supplemented by bundled external entries.
# model_catalog_json = "custom-models.json"


# =============================================================================
# 2. PROVIDERS (transport, auth, optional remote catalog)
# =============================================================================

# Built-in `openai`: identity, base_url, and auth are NOT replaceable here.
# Only `model_catalog_url` (allowed ChatGPT hosts only) and
# `standalone_web_search_provider` are honored.
# [model_providers.openai]
# model_catalog_url = "https://chatgpt.com/backend-api/codex/models"

# Shipped third-party override (`fireworks`): replaces the built-in definition
# in FULL (include base_url, env_key, wire_api, etc.).
[model_providers.fireworks]
name = "Fireworks (Corp Proxy)"
base_url = "https://proxy.example.com/fireworks/v1"
env_key = "CORP_FIREWORKS_KEY"
wire_api = "responses"

# Shipped third-party override (`gemini`): replaces in full and uses
# an `x-goog-api-key` env header. The provider ID selects the transport.
[model_providers.gemini]
name = "Gemini (Custom Endpoint)"
base_url = "https://gemini-proxy.example.com/v1beta"
env_http_headers = { "x-goog-api-key" = "GEMINI_API_KEY" }

# Custom third-party provider with its own remote `/models` catalog.
[model_providers.lab]
name = "Lab Gateway"
base_url = "https://lab.example.com/v1"
model_catalog_url = "https://lab.example.com/models"
env_key = "LAB_API_KEY"
wire_api = "responses"         # or "chat_completions"

# Another custom provider (e.g. corporate router for rebinding a Fireworks model).
[model_providers.corp]
name = "Corp Router"
base_url = "https://router.example.com/v1"
env_key = "CORP_API_KEY"
wire_api = "responses"


# =============================================================================
# 3. ROUTES (user config / user profiles only — never project config)
#    Keys are ALWAYS canonical slugs. Only `model_provider` is supported.
# =============================================================================

# 3a. Bind a custom model to `lab` without changing the OpenAI default.
[external_models."lab-model-v2"]
model_provider = "lab"

# 3b. Rebind a bundled non-Gemini model for new threads. Existing
#     `fireworks` threads and their same-model forks stay on `fireworks`.
[external_models."accounts/fireworks/models/glm-5p3"]
model_provider = "corp"


# =============================================================================
# 4. PICKER VISIBILITY (derived view preference — ALWAYS keyed by canonical slug)
# =============================================================================
[model_picker_visibility]
"gemini-4-neon" = false                     # hide from picker; `-m gemini-4-neon` still works
"cursor-agent/claude-haiku-5-5" = true      # unhide a bundled hidden entry


# =============================================================================
# 5. REJECTED / INVALID EDGE CASES (all produce config or startup errors)
# =============================================================================

# INVALID — bundled Gemini models cannot be rebound away from `gemini`:
# [external_models."gemini-4-neon"]
# model_provider = "gemini-alt"

# INVALID — native runtime models cannot bind an HTTP `model_provider`:
# [external_models."claude-code/opus-5-6"]
# model_provider = "lab"

# INVALID — non-native external_models entry without `model_provider` (if not bundled):
# [external_models."unknown-model"]
```

## Layer details and exact rules

### 1. Provider (`[model_providers.<id>]` or `NativeRuntime`)

Defines transport and authentication: `base_url`, `wire_api` for configurable transports, auth/headers, and optional `model_catalog_url`. The `gemini` provider ID alone selects Gemini Interactions. Remove the old `wire_api` line from `[model_providers.gemini]` in shared configs: SEN ignores valid transport selections there, but both SEN and stock Codex reject the old Gemini value. Keep the shared default on a provider stock Codex can use.

- **Built-in provider override rules:**
  - `openai` is **not** fully replaceable: its built-in identity, inference routing, and authentication are retained, and `[model_providers.openai]` only accepts an allowed ChatGPT-host `model_catalog_url` and `standalone_web_search_provider` ([lib.rs](../codex-rs/model-provider-info/src/lib.rs)).
  - `openai-api` is an opt-in provider for `https://api.openai.com/v1` using `OPENAI_API_KEY` and Responses WebSocket with HTTP fallback. It uses the bundled Codex catalog rather than the public `/v1/models` list and does not change `openai` or bind any models automatically. An existing `[model_providers.openai-api]` table still replaces the default in full.
  - Shipped third-party defaults (`fireworks`, `together`, `gemini`) are inserted only if not already configured, so a user-defined table for those IDs replaces the shipped definition in full ([config/mod.rs](../codex-rs/core/src/config/mod.rs)).
- **Native runtimes** (`claude-code/…`, `cursor-agent/…`, `agy/…`) are identified from the canonical slug prefix (`NativeRuntime::for_model`) and cannot specify an HTTP `model_provider` ([external_models.rs](../codex-rs/models-manager/src/external_models.rs)).

### 2. Catalog (`ModelInfo`, selected by provider configuration)

Defines model capabilities and metadata (`slug`, `display_name`, `description`, `context_window`, `supported_reasoning_levels`, `tool_mode`, `input_modalities`, `visibility`, `priority`, `model_messages`).

Catalog selection in [provider.rs](../codex-rs/model-provider/src/provider.rs) follows a branch order rather than a remote-first merge:

1. **Unsupported/retired provider:** empty static catalog.
2. **Explicit local catalog (`model_catalog_json`):** `StaticModelsManager` (checked *before* constructing any remote endpoint manager). Bundled external entries supplement it without overriding exact-slug entries already in the file.
3. **Gemini:** `StaticModelsManager::for_bundled_provider("gemini")` (bundled Gemini entries).
4. **Remote-capable manager (`OpenAiModelsManager`):** uses `model_catalog_url` (`with_provider_catalog()`) when configured, or OpenAI `/models` discovery/cache with bundled `models.json` (plus `external_models.json`) as fallback.

If a selected model is missing from the chosen catalog, SEN synthesizes fallback metadata; fallback metadata only supplies default capabilities and is not evidence that the provider serves that model.

### 3. Route (`[external_models."<canonical-slug>"]`, user layers only)

Overlays `model_provider` onto bundled routes (`BUNDLED_ROUTES` from [external_models.json](../codex-rs/models-manager/external_models.json)) without creating catalog rows or patching metadata ([external_models.rs](../codex-rs/models-manager/src/external_models.rs)).

- **Identity:** A `slug` identifies a catalog row; the route references a connection by **provider ID**. The active HTTP window saves **(canonical model, provider ID)**. The session creation record identifies the original route, not necessarily the active one. A provider rebind applies to new conversations. Existing conversations and their same-model forks keep the saved provider; never silently redirect their history ([session/mod.rs](../codex-rs/core/src/session/mod.rs)).
- **Outgoing wire model:** The canonical slug is usually sent as the API `model`, but provider wire logic may translate it—for example, Fireworks translates `accounts/fireworks/models/deepseek-v4p1-flash-1214` with `service_tier = "ultrafast"` to `accounts/fireworks/routers/deepseek-v4p1-flash-1214-ultrafast` without changing the saved canonical slug ([fireworks.rs](../codex-rs/core/src/client/fireworks.rs)).
- **Gemini restriction:** Bundled Gemini models cannot be rebound away from `gemini` ([external_models.rs](../codex-rs/models-manager/src/external_models.rs)).
- **Explicit routing:** Saved root handoffs and user-spawned children share one route check: native runtimes select their runtime, explicitly bound models select their bound provider, and unbound models route back to the user's configured non-bound base HTTP provider (default `openai`, honoring managed requirements, user profiles, and `config.toml`). The destination catalog must contain the selected model, and inheritance alone never switches providers. If the configured base provider is itself catalog-bound or unavailable, unbound child models are rejected before startup ([external_model_provider.rs](../codex-rs/core/src/config/external_model_provider.rs), [child_config.rs](../codex-rs/core/src/agent/child_config.rs)).

### 4. Derived Picker & UI View (`ModelPreset`, `[model_picker_visibility]`)

- **`model/list` (`app-server`):** Filters the active catalog by provider scope, policy, and credential presence ([model_catalog.rs](../codex-rs/app-server/src/model_catalog.rs)), applies `[model_picker_visibility]` overrides by exact canonical slug, and emits `ModelPreset` (`model` = canonical slug, `display_name`, `description`, `show_in_picker`, `is_default`).
- **TUI & `spawn_agent`:** TUI labels models by `display_name`; `spawn_agent` filters its `<model_catalog>` and resolves context windows through the same subagent route check, using the base provider's loaded or bundled catalog for models routed there, without performing discovery ([model_catalog.rs](../codex-rs/core/src/agent/model_catalog.rs), [turn_context.rs](../codex-rs/core/src/session/turn_context.rs), [spec_plan.rs](../codex-rs/core/src/tools/spec_plan.rs)).

## Using extra providers alongside OpenAI (practical caveats)

Keep these two seams in mind when mixing custom providers with the default OpenAI provider:

1. **Global `model_catalog_json` vs. per-provider `model_catalog_url`:** Top-level `model_catalog_json` applies globally and replaces OpenAI's bundled and remote `/models` discovery unless you include OpenAI models in that file or isolate it in a `--profile`. To keep OpenAI discovery live while using an extra provider, prefer `model_catalog_url` on `[model_providers.<id>]` plus `[external_models."<slug>"]` bindings; note that `model/list` on the default `openai` provider does not aggregate other providers' `model_catalog_url` entries into the OpenAI picker, though bound models remain directly selectable (e.g. `-m lab-model-v2`) and appear when targeting that provider.
2. **Per-provider override asymmetry:** `[model_providers.openai]` keeps built-in auth/routing, `[model_providers.fireworks]` and `[model_providers.together]` replace their shipped definitions in full and allow rebinding, and `[model_providers.gemini]` replaces the shipped definition in full while retaining the fixed Gemini transport and requiring an `x-goog-api-key` environment header.

## Provider implementation rules

### Same-thread OpenAI billing

With `OPENAI_API_KEY` in the app-server environment, a ChatGPT user thread on the default OpenAI endpoint starts in **Automatic**: subscription → credits → API. ChatGPT handles plan usage and credits. The first API request in each loaded thread shows a separate-billing warning and continues without confirmation. Without the key, billing stays on ChatGPT.

Use `/model` → **OpenAI billing…** while idle to switch to **API only** or **ChatGPT only**, or return to **Automatic**. The setting applies to inference and compaction in this thread, not children or auxiliary services. It lasts until unload, not just until client disconnect. It does not change the model, thread ID, login or saved defaults.

Only an ordinary usage-limit rejection before accepted output triggers fallback. Retry the rejected sampling step, not completed tools. Do not switch on percentages, throttling, overload, authentication or spend-control errors. Keep the model instead of switching to Reserve. Return at reset or confirmed recovery; without a reset time, try ChatGPT again next turn.

Keep credential-specific connections and reasoning replay separate within the loaded thread. Do not rewrite saved history or block switching just because an item is encrypted. Pass existing opaque checkpoints through unchanged; the receiving organization may reject them. Use text summaries for new compactions while API routing is enabled. Version 1 of `thread/openaiBilling` reads the setting when `mode` is omitted.

### Catalog-bound model providers

- Bundled external entries supplement custom `model_catalog_json`. Exact IDs already in the custom JSON retain their metadata.
- User `[external_models."<canonical model ID>"]` tables accept only `model_provider`. A routing table does not create a catalog row or change its metadata. Allow definitions in user config and user profiles only, not project config or session overrides.
- For a custom local catalog, use `model_catalog_json` with complete entries to add models or replace metadata. When using `model_catalog_url`, the provider catalog owns discovery, metadata, and admission.
- Use exact catalog IDs for model selection and keep native runtime selection separate. Persist the canonical model and provider. If an override rebinds a saved model to a different provider, keep the existing chat on its saved provider. Preserve managed provider requirements. Do not infer routing from slashes or remote catalog metadata. Keep endpoints and credentials in user provider configuration.
- SEN ships Fireworks and Together AI Responses endpoints and Gemini Interactions. Set `FIREWORKS_API_KEY`, `TOGETHER_API_KEY`, or `GEMINI_API_KEY` in the app-server environment; no provider table is required. A configured provider table replaces its shipped definition in full. The model picker omits routes blocked by provider config, managed policy, or missing required environment credentials; it does not probe entitlement or service health.
- [System1 is disabled on Fireworks and Together](porting-from-codex.md#preserve-the-cached-prefix) because changing reasoning effort can invalidate the prompt cache. Manual effort controls remain available on models that support them.
- DeepSeek V4.1 Flash 1214 selects `fireworks`, without a profile or custom role. Default to 272,000 context tokens; allow explicit overrides through 1,000,000. Use Code Mode only. Encode `exec` as a function only on the Fireworks Responses wire; keep canonical calls and saved history as Code Mode. Default to Standard. Route `ultrafast` through the Ultra-fast router without changing the saved model.
- GLM 5.3 and Inkling 2 Mini (`accounts/fireworks/models/inkling-2-mini`) select `fireworks`. Use Code Mode only on Responses, with Standard as the only catalog tier. Inkling 2 Mini accepts text and images. Apply ordinary resume admission, with no exception for chats saved under another provider.
- Together AI: `deepseek-ai/DeepSeek-V4.1-Flash-1214`, `zai-org/GLM-5.3`, `zai-org/GLM-5.3-Flash`, and `thinkingmachines/Inkling-2-Small` select `together`. Use native Responses with freeform Code Mode alongside direct tools and client-side `tool_search`. Default DeepSeek and GLM models to 272,000 context tokens and Inkling 2 Small to 300,000. Allow overrides up to 1,000,000. All except GLM 5.3 accept images. Together’s [Responses list](https://docs.together.ai/docs/inference/responses-api#supported-models) still names the 1017 checkpoint. The [1214 model page](https://www.together.ai/models/deepseek-v4-1-flash-1214) documents Chat Completions, not Responses. Inkling 2 Small works in live checks despite its omission from the Responses list. Keep these routes separate from Fireworks on resume.
- Gemini 4 Neon selects `gemini`. A custom `[model_providers.gemini]` must supply the key through the `x-goog-api-key` environment header. Default to direct tools. Honor `code_mode` and `code_mode_only` for SEN-owned execution. Keep the wire text-only. Always send `store: false`: it disables stored Interactions, not provider abuse-monitoring logs. Replay opaque thought steps only on Gemini. Do not send OpenAI credentials or Responses Lite fields.
- Set `[model_picker_visibility]` by exact catalog slug. For example, `"gemini-4-neon" = false` hides Gemini without disabling explicit selection or resume. `true` shows an eligible hidden catalog entry; it cannot add an entry or bypass access checks. Unlisted slugs retain their catalog visibility.
- Show catalog display names in the picker; use canonical IDs for Claude Code and Cursor Agent selection. Do not add HTTP bindings or change native selection. Use a [provider window](porting-from-codex.md#saved-forks-and-upstream-sides) for eligible changes of HTTP route or native runtime. This includes configured Chat Completions bindings, not only bundled Responses models. Otherwise offer a separate portable fork. Blank sessions start fresh; existing same-provider in-place changes stay in place.
- Admit valid bound/native inputs and resumes independently of the global HTTP-provider default. Validate saved and requested identities separately. Overrides do not exempt unrelated saved chats. Require the current provider definition and valid config. Preserve mandatory policy, config errors, missing-provider checks, and history/runtime boundaries. Classify routes by in-memory bindings or runtime detection, not discovery. For unbound API models, keep upstream saved-provider admission.
- For user-spawned children from a catalog-bound third-party provider, resolve selected models through one shared subagent route check. Native runtimes and explicit bindings keep their routes. An unbound model selected by the caller or child defaults routes to the configured non-bound base HTTP provider (default `openai`), subject to managed requirements and the destination catalog. Inheritance alone never selects a different provider. If the base provider is catalog-bound, missing, or unsupported, reject unbound selections instead of guessing a provider. Advertise base models and context windows from the destination's loaded or bundled catalog without fetching from it or refreshing its credentials. Adding a route to OpenAI does not close its catalog. Preserve ordinary main and internal worker routing.
- Keep upstream catalog/API model types. Hidden bundled entries remain explicitly selectable. See the [subagent fork rules](porting-from-codex.md#subagent-context-windows-reasoning-defaults-service-tiers-and-picker) and [portable handoff rules](porting-from-codex.md#saved-forks-and-upstream-sides) for shared SEN policies.

For example, with a provider named `lab` already configured and a complete `lab-model-v2` entry in `lab-models.json`:

```toml
model_catalog_json = "lab-models.json"

[external_models."lab-model-v2"]
model_provider = "lab"
```

Select it with `codex -m lab-model-v2`. Restart the server and TUI after changing model routes on a remote backend.

Any provider can select independent OpenAI authentication for standalone search. For example, set `standalone_web_search_provider = "openai"` in `[model_providers.fireworks]`. Resolve the override from the selected model's current provider, including catalog bindings and model switches. A match enables the existing standalone path without a global flag. Disabled search, provider capabilities, and MCP/backend exclusions still apply. Reuse the upstream extension, native defaults, and existing tool-output/history path. Do not silently fall back between services. Send the usual recent context to the selected OpenAI backend. A matching non-OpenAI provider exposes the ordinary `web_run` executor: namespaced Fireworks calls did not produce dispatchable function calls in the live check. Native OpenAI keeps `web.run`.

For Fireworks, defer MCP/app and desktop dynamic tools in the harness. Discover them with an ordinary function call. Expose only selected tools on later requests. Keep explicitly direct-only namespaces. Do not send native tool-search items or undiscovered schemas to Fireworks. Keep native tool search where supported. On resume, resolve discovered tools against current permissions.

### Retired cloud providers

SEN does not run the native Amazon Bedrock (Mantle or Runtime) or Google Cloud Vertex AI providers. Keep legacy provider config and saved history readable, keep credential redaction and logout, and preserve the non-Bedrock GovCloud probe reply. Do not silently replace a retired provider with another route. Custom Responses endpoints can still use environment-key or command-backed bearer auth. Gemini Interactions is separate and remains supported.

### Model catalog ownership

- Keep [`codex-rs/models-manager/models.json`](../codex-rs/models-manager/models.json) upstream-owned. Accept upstream sync changes. Do not freeze it or make personal/fork edits.
- Keep personal edits only in `/home/trungnt13/codes/tngo-workflow/configs/model-catalogs/models.json`, never in the built-in catalog.
- Across bundled external routes, give each model the same default effort and context window on every provider. Default Opus 5.6, Haiku 5.5, and GPT-6.3 Astra to Low; Gemini 4 Neon to Medium; GPT-6.2 Sol, Sonnet 5.6, DeepSeek V4.1 Flash, and GLM 5.3 to High; GPT-6.1 Terra to Extra High. Default Opus, Sonnet, and Sol to 484,000 context tokens, Haiku to 200,000, Astra, Terra, and Gemini 4 to 420,000, and all DeepSeek and GLM models to 272,000. The upstream-owned OpenAI catalog is exempt. These defaults are separate from [System1 choice limits](porting-from-codex.md#effort-selection).

### Session HTTP transport reuse

Reuse one model HTTP transport per session through the route-aware pool. Rebuild on changes to resolved client factory, endpoint, redirect policy, auth owner, runtime, or default headers. Resolve auth and check routing and policy per request. Token refresh alone keeps connections. Keep TLS, CA, proxy, cookie, redirect, and managed-destination policy. Exclude auxiliary clients and WebSocket lifetime.

### Content-provenance wire compatibility

Keep upstream per-content provenance in local history, prompt assembly, and compaction. Until deployed endpoint support is established, omit only `content_item_metadata` from shared ordinary Responses HTTP/WebSocket request copies, including Responses Lite. Keep other internal metadata and the original prompt. Responses Lite does not guarantee support. This withholds server-side per-part attribution; it does not enable full wire provenance.

## Native model runtimes

### External runtime boundary

Separate SEN tool execution from native inference. Use `core/src/external_runtime` for session integration and `ext/external-runtime` for shared process, framing, and cleanup code. Share neutral start, prompt, outcome, and error types. The Claude Code, Cursor Agent, and Antigravity drivers own their protocol encoding. Preserve canonical history encoding and checkpoint hashes.

Reuse the session’s tool transport across sequential calls without caching tool permissions or results. Cursor’s persistent SDK helper calls the bridge directly with HTTP keep-alive. Antigravity uses the session’s MCP endpoint directly. Neither needs a per-call SEN process. Claude’s plugin reuses a helper pipe as described below. Never retry a call automatically after a transport failure.

Use one bridge surface for all three runtimes. Default to compact Code Mode instructions with live nested declarations in `ALL_TOOLS` and ranked discovery when enabled. Honor catalog overrides. Discover only current direct-only tools through `direct_tool`; invoke them there, not inside `exec`. Keep the tool router authoritative for each call. Check callback connectivity and the encoded response budget before taking queued mail. Defer overflow in order without losing the original tool result.

For Memento, send window metadata, recent note hints and recovery guidance with the initial context. Deliver the low-context reminder at a prompt or SEN tool boundary when a usage sample is available. Suppress repeats until rollover, observed provider compaction or cold restart. Without a configured or catalog threshold, remind when one third of the native window remains. Use `direct_tool` with name `new_context` and empty arguments. Saving and reading checkpoints are agent decisions, not reset prerequisites. Close the old native response before resuming the same SEN turn with a fresh conversation. Keep the prior window recoverable through recall where available. Never resume the retired provider conversation against replacement history; verify the predecessor window when recovering a pending transition.

Apply the [shared rollover policy](porting-from-codex.md#context-budget-and-compaction) before admitting the next native prompt. Use the latest measured input, not a forecast of the next prompt. Defer automatic rollover when linkage is uncertain, history contains undelivered input or tools are still running. Inside a single Antigravity or Cursor turn, SEN cannot veto provider compaction. Report a completed native checkpoint or SDK summary separately from a SEN reset; do not install its text as SEN history.

Store native runtime state only in `$CODEX_HOME/native-runtime` (`~/.codex/native-runtime` by default).

Delete all thread-private runtime files (linkage, diagnostics, login markers) only with exclusive runtime ownership. Keep native conversation history. In opt-in failure diagnostics, record bounded CLI versions from protocol initialization. Do not launch extra CLIs or gate admission on versions.

### Native transport limits

- For Claude Code, Cursor Agent, and Antigravity, cap each ordinary JSON frame at 8 MiB in either direction. This is a SEN transport limit, not a provider context or output limit. The separate 1 MiB native MCP HTTP request cap is unchanged.
- For supported image frames, cap input at 31 MiB and Claude image echo/replay at 32 MiB.

### Native System1 adaptation

See the fork guide for shared [System1 settings and cadence](porting-from-codex.md#system1).

Use validated input and supported efforts. Skip Decisions warmup. Save the confirmed effort in the turn record, then save the manual settings. Retain the selected effort on resume with unchanged settings.

- Claude Code can adapt at [foreground tool batches](porting-from-codex.md#claude-code-step-activation) and turn start. Confirm effort before submission.
- Cursor must advertise and confirm effort. Select before the first prompt only. Later overrides do not prove cache reuse.
- Antigravity does not support System1. Manual effort applies at launch, so a change reopens the saved conversation. Reuse a matching prewarm. Report the launch option, not server telemetry.

#### Why System1 is disabled on Antigravity

Changing effort costs too many uncached input tokens. In our tests, each effort level behaved as if it had its own prompt cache. Google does not expose the cache key, so this is an inference from token counts. We found no AGY control that avoids the miss.

Measured on December 27, 2026 with AGY 1.6.4 and Gemini 4 Neon:

- **The miss follows the effort change, not the restart.** After reopening a conversation at the same effort, the next step read about 9,800 tokens from cache in 3 of 3 runs. After a change to a level not yet used, it read none in 7 of 7. Changing effort without a restart also missed.
- **We found no prompt change that explains it.** Captured requests on both sides of a change had the same existing conversation, instructions and tools. AGY changed the model variant (such as `gemini-4-neon-low` to `gemini-4-neon-high`), `thinkingLevel`, request IDs and labels, and appended the new messages. We do not know which difference separates the caches.
- **Returning to a level is cheaper, not free.** Its earlier cache still worked, including after 7 idle minutes, but content added since then was uncached. One return read 17,074 uncached and 17,308 cached tokens.

One ACP turn, stopped and continued through a hook at each change:

| Step | Cached tokens | Uncached tokens |
| --- | ---: | ---: |
| First switch to High | 0 | 23,052 |
| Return to Low | 17,308 | 17,074 |
| Return to High | 28,656 | 17,140 |

AGY also cannot change effort inside its running loop. ACP accepts `thought_level` during a turn and reports the new value, but AGY's saved generation records kept the old effort, even with a steer. Hooks cannot set effort. A `PreInvocation` hook can stop the loop after a tool so SEN can continue at another effort. That worked in a prototype, but the cache cost remains.

Reconsider only if a first switch to an unused level reads the existing conversation from cache. Compare it with a same-effort control, and check AGY's saved generation records, not its settings receipt.

### Claude Code thread runtime

Claude and Cursor share SEN tool execution, process ownership, framing, checkpoints, and cleanup. Keep provider authentication and wire adapters separate. Do not duplicate execution loops.

**Selection and settings**

- Explicit `claude-code/<model>` selects official persistent `claude -p` for mains and SEN children. At launch, expand versioned `sonnet-`/`opus-` suffixes to native `claude-` names. Pass others unchanged. Keep saved IDs. Other models retain upstream inference.
- Bundled Sonnet and Opus 5.6 use `claude-code/sonnet-5-6` and `claude-code/opus-5-6`. Use `claude-code/claude-haiku-5-5` (Low) for inexpensive delegation. Do not rewrite saved 5.5 IDs or merge the separate Claude Code and Cursor IDs.
- Allow SEN-only workspace-root, config, and capability metadata updates. Keep the original native executor unless starting a fresh thread. A cwd change keeps the native session: reopen an idle saved Claude process in the new cwd, or wait until its background work ends.
- Keep upstream `models.json` unchanged. Bundle native entries in [`external_models.json`](../codex-rs/models-manager/external_models.json). Append entries to default catalogs, including cached/remote catalogs. Override duplicate IDs without changing cached payloads. Provider-owned catalogs stay authoritative. Custom catalogs retain their metadata for duplicate IDs. Native model/effort access stays native-owned; metadata grants no access.
- Show CC entries without OpenAI login. Do not mark them API-supported to bypass filtering. Keep ordinary model defaults.
- Discard inherited config/profile tiers for native sessions. Only Default passes explicit request/session-flag tier validation. Reject unsupported persistent or turn-only tier changes before committing settings. Keep OpenAI tier resolution.
- Confirm picker runtime changes. Preserve session defaults. Never silently fork after a rejected same-chat switch.
- Same-model/provider effort changes keep the conversation and saved model defaults. An effort-only resume restores the saved model. A busy refusal before dispatch leaves the session alive. At the next idle boundary, apply native control, require confirmation, then save effort before input. Keep process, session ID, and history; never rebuild context. On cold resume, restore saved effort before requested changes. Reject unsupported changes before prompting, without fallback.
- Preserve cache-relevant context without promising keys or hit rates. Claude cache-prefix preservation depends on server-controlled `per_turn_effort_active`.
- For SEN children, use available catalog effort defaults/support. Unlisted native IDs work without OpenAI fallback metadata. If a role changes the external model, replace only inherited parent effort with the new catalog default. Leave it unset without metadata. Validate explicit spawn, role, and configured subagent effort. Do not discard unsupported choices. Same-model roles keep inherited effort. Keep OpenAI role behavior.
- Even with custom descriptions or hidden catalogs, V2 spawn descriptions explain that native or cross-provider spawns require `fork_turns="none"`.

**Ownership and input**

- SEN owns Claude tool execution, permissions, instructions, skills, agents, queues, display, and process lifecycle. Persistent Claude owns subscription inference, native conversation state. Cursor uses the same SEN execution boundary and its own SDK inference and conversation state.
- Use canonical SEN base/project/role instructions, skills, environment context, and tool guidance. Deliver stable initial context once and subsequent changes incrementally. Keep durable accounting across warm turns and new-session cold resume. Never rewrite history, replay completed tools, or redeliver bridge results as context.
- Preserve explicit queued plaintext context, user input, images, and agent communication. Warn and skip encrypted injections; do not forward ciphertext. Keep Page filtering separate from genuine user input.
- Only for SEN-launched Claude, disable native tools, MCP servers, skills, instruction discovery, and unrelated plugins. Admit only the SEN bridge extension. Warn and continue if Claude reports tools other than SEN’s. Fail on unsupported launches. Never fall back to native execution. Keep personal settings, native installation, and standalone behavior unchanged.
- Disable built-in agents. Send settings, the ToolSearch deny list and the local bridge plugin in the first initialize request. Require all three receipts and the bridge’s readiness signal before submitting input. Do not compare plugin, skill, command or agent inventories. Do not retry an unconfirmed launch with weaker isolation.
- Keep subscription auth and managed policy. Do not use minimal launch mode that requires API-key billing. Separate native context-window and child cache settings from tool ownership.
- Matching schemas do not prove instruction or execution parity. Claude receives the base as its system prompt and incremental developer/user context as labeled user-frame content. Labels do not grant native developer-role precedence. Validate relevant behavior without claiming identical instruction hierarchies.

**Communication and display**

- Claude mains, children, and eligible Sides use ordinary SEN's canonical router and Code Mode worker under existing permissions and Side restrictions. Adapt only protocol schemas/results. Do not duplicate registries, inference loops, or tools.
- Keep bridge entrypoints stable. Resolve discovery and execution against current authorized capabilities. Keep deferred discovery, parallel Code Mode, yield/wait, cancellation, approvals, structured errors, and supported media results. Matching inventories do not prove provider-hosted capability parity.
- Own the captured step, dispatch worker, cancellation, and result accounting across turns and continuations. Stop/drain owned calls before marking linkage clean. Record each call/result once. Never automatically retry uncertain side effects.
- Share local transport and cleanup, with separate protocol adapters. Keep credentials in owner-only descriptors, never prompts/argv. Require no external JavaScript/Python runtime. Claude plugin names may resemble MCP names, but dispatch uses the local JSON bridge. For Claude, reuse one session-owned helper for sequential JSONL requests, including discovery and attestation. Check reply IDs. Overlapping calls use separate helpers. Retire a failed or aborted pipe without replaying its call. Open a replacement on the next request.
- Send board notices only to running turns through the supported collaboration tools. Never wake idle children.
- For busy Claude children, queue UUID-stamped user input without Send now or another interrupt. Deliver at a tool boundary without rejecting running tools. Require `system/init` capability `interrupt_send_now_v1`; otherwise deliver at turn boundaries. Persist input before submission. Reconcile every submitted command before clean idle. Submit input handed over at the idle boundary before ending the turn. Idle `send_message` stays queue-only; keep Codex delivery. For urgent redirection, use `interrupt_agent`, then `followup_task`, with normal interrupt safeguards.
- Claude's native `session_state_changed` idle signal governs completion with a successful result and reconciled queued input. Do not veto it with `background_tasks_changed`: the snapshot includes nonblocking shells, and draining them need not emit idle again. Keep background-work restrictions on settings changes, forks, and auth recovery. Notifications grant no authority. Plain interrupt leaves background shells running; keep confirmation rules. A notification result answers new input only after that input succeeds, not from a turn between SEN turns.
- One owner consumes Claude events throughout the loaded session and serializes input and control. Project native continuations promptly in a separate internal SEN activity/turn. Do not send native prompts, invent user input, or reopen completed turns. Append history and count usage once. Idle with only background shells accepts input normally. Root input during autonomous continuation waits for its next idle boundary. Keep capability-gated child steering. Own consumer shutdown and cleanup. Do not tail transcripts or add readers.
- Show Claude's thinking text as ordinary commentary when the stream marks the message `thinking_display: "updates"`. Claude writes these notes for the user in place of text. Never show thinking text from other display modes as a message.
- Show native tool/skill/task events in existing MCP cells for streaming, disclosure, grouping, and replay. They are not execution/context items. Attribute native child activity without SEN threads. Preserve failures and avoid duplicate bridge events. Count distinct observed native child tasks in completed-turn `ag`, deduplicated across lifecycle/replay. Do not inflate active ancestor counts with history.

**Login and permissions**

- Resolve `claude` through PATH. Keep native subscription login. Do not extract subscription credentials or implicitly enable API billing. Strip API-key, cloud-provider, and login-profile selectors from SEN-launched processes. Route questions through available SEN tools under normal child restrictions.
- Use deterministic subscription login over shared app-server chat requests/responses, without Desktop changes. Explicit `claude login` starts Claude subscription sign-in in any main chat, including GPT parents, without changing models. Children cannot start interactive login.
- Keep exchanges display-only, outside model history/rollouts. Intercept replies before ingestion, history, hooks, or inference. Send codes only to the official Claude login subprocess. Keep them out of model requests, logs, and rollouts. Client drafts/recall are accepted.
- Fail closed on expiry/interruption. Give unrecognized replies fixed restart instructions, without normal ingestion. Only explicit non-secret actions exit or restart login. Keep a code-free pending marker across backend restart/resume, without codes, OAuth state, or checkpoint changes. Keep output private and errors fixed. Verify subscription auth without Console/API key/cloud fallback.
- Login never authorizes replay. Apply SEN permissions, sandbox, and approvals to native-runtime bridge calls.
- Claude uses `--dangerously-skip-permissions` and `--permission-prompts none` for its isolated bridge, not to grant SEN tool permissions. Keep managed policy. Reject unexpected native approvals. Route ordinary SEN approvals through SEN.

**Recovery and cleanup**

- Keep one CLI process per loaded Claude session, private native linkage, and unfinished-turn state. Resume known-clean sessions created under SEN-owned execution. Reject pre-bridge linkage without migration or replay. Never automatically replay uncertain submitted input or completed tools. After an unconfirmed turn, resume the same native session with new input only and warn that earlier tool actions may already have taken effect. Do not compare saved input fingerprints. If another process owns the native linkage or the runtime reports a different session, warn and continue. The shared history writer lock still allows only one SEN process to write a saved chat.
- Foreground completion and warm input eligibility do not establish durable recovery safety. Keep linkage uncertain while background work can produce continuations, protocol activity is unresolved, or native output is unpersisted. Mark it clean only after confirmed reconciliation and rollout flush. Never replay input to recover uncertain state.
- Reconcile batched and folded input using the bounded `user_message_uuids` list, falling back to the singular ID. Reserve steering before recording it. On Stop, withdraw unread steers individually before interrupting. Carry only the confirmed unconsumed suffix into the next input. Load selected skills and capabilities outside the event loop while the input stays queued, then deliver their instructions with it. If the turn ends or loading fails first, leave the input for the next prompt. Do not discard unrelated notifications or retry uncertain work. Ignore Claude transport heartbeats in every phase without extending deadlines.
- Drain final output on shutdown. A `session_writes_lost` event for the current transcript invalidates saved resume and fork linkage without retracting a completed answer. Global configuration loss alone does not invalidate the transcript. Invalidate uncertain linkage after a failed exit or incomplete shutdown drain. Exit 1 after a reconciled auth or usage-limit error is expected only with a complete drain and empty stderr. Reject saved launches with `CLAUDE_CODE_SKIP_PROMPT_HISTORY` enabled. Suppress inherited automatic idle exit and interrupted-turn replay.
- UUID-stamp native input. After SEN interrupt, retain the process only with matching successful acknowledgement, explicit empty queued-input receipt, explicit idle, and stopped observed native children. Persist clean linkage before another turn. On missing confirmation, timeout, disconnect, or forced abort, kill the owned group and keep linkage dirty. Give bounded cleanup grace only to external tasks.
- Track native task ID and latest run ID. Resumes keep task IDs with later-sorting run IDs. Starts or terminals with older or missing run IDs cannot replace or clear a newer run.
- Resume aborted-streaming/aborted-tools results only after SEN-requested interrupt, the submitted UUID's cancelled-command receipt, and confirmed cleanup above. Continue with new input. Do not assume tools had no effects.
- A structured Claude auth failure is failed but resumable only after command reconciliation, confirmed idle, and no uncertain tools/children. Persist consumed input and clean linkage before reporting failure. After login, accept only new input.
- A structured Claude usage-limit failure (`api_error: usage_limit_reached`) on submitted input is likewise failed but resumable, even after tool work. Require the error result, reconciled commands, confirmed idle, and no live native agents or background work. Report separately from auth. Keep the idle process running: a temporary side fork cannot be started again. After reset, accept only new input. Other provider errors need explicit recovery.
- Bound frames, stderr, and cleanup waits. Kill only owned processes, preserve primary failures, and retain diagnostics only by request. Record pre-cleanup state separately from final exit status, including whether the CLI had stopped.
- Give each native CLI a unique inherited ownership marker. Combine markers and verified live ancestry to identify detached tools after CLI exit. Never signal SEN's process group. With unreadable environments, require verified ancestry; unrelated processes such as SSH sessions must not fail cleanup. Cleanup is not sandboxing: processes can escape by clearing markers and leaving observable ancestry.

**Images and lifecycle**

- Forward user images as typed blocks in text/image order. Preserve delivery checkpoints. Reuse processing for inline data/local attachments. Injected SEN context remains plaintext-only. Keep prepared image bytes inline in native history without OpenAI uploads/replay transformations.
- Validate before recording input or advancing checkpoints. Apply the [native transport limits](#native-transport-limits).
- Explicitly reject unsupported history forks, rollback, runtime switches, and native-only operations. Suppress native prewarm and title inference. Native memory extraction can summarize saved SEN transcripts.
- Saved forks use portable history and a new native session. Native Side uses the smaller [Side handoff](porting-from-codex.md#saved-forks-and-upstream-sides) for both saved and temporary chats. Neither clones native runtime files.
- External threads use only Default collaboration, never guardian review. Keep mandatory managed-execution restrictions. Native turns have no total deadline. Keep cancellation and bounded cleanup during tool/background-agent work. Do not cap prompts by approximate tokens or truncate instructions. Claude manages context within transport limits.

**SEN-only Claude launch configuration**

`[native_runtimes.claude_code]` applies only to SEN-launched Claude processes: roots, children, Side, and cold resume. Require the SEN bridge for every launch. Never modify Claude user/project settings, skill files, installation, or authentication. Native managed policy and mandatory SEN child/Side restrictions remain authoritative.

- `page_context` is `inherit` (default), `when_present` or `off`. Filter only queued Page snapshot/instruction blocks, not user messages or unrelated context. `when_present` omits Page context only when queued snapshots explicitly show no Page and native history has no earlier Page context. Keep clearing snapshots after forwarding a Page. Missing or malformed snapshots preserve context. Leave Cursor and saved history unchanged.
- Capture launch settings per process. Config edits do not restart live processes or change loaded Page filtering. Cold launch/resume uses current config, but existing Claude roots and children keep their saved compaction window. Saved native prompt snapshots may still retain earlier context.

**Claude context and usage**

- Use the [shared SEN window policy](porting-from-codex.md#subagent-context-windows-reasoning-defaults-service-tiers-and-picker) for the native working window. New roots use explicit `model_context_window`, otherwise the normal catalog window. If Claude lacks a normal window, use 200,000 rather than opting into extended context. Bind the window to linkage. Changes need a new child chat; mains/forks keep the main's original window.
- Reject explicit settings outside 100000–1000000 tokens before catalog clamping. Set `CLAUDE_CODE_AUTO_COMPACT_WINDOW` in the process environment and flag settings. Override inherited environment/user/project settings, not native managed policy. Disable 1M mode at or below 200,000 tokens. Larger settings can require a provider capacity of 1M even though the working window is smaller.
- The window is soft, not a hard capacity or exact trigger. Native capacity clamps it; output reserves and compaction headroom reduce it. For saved chats with SEN rollover enabled, set `DISABLE_COMPACT=1` in both the process and initialization settings. At a safe foreground `PostToolBatch`, stop before the next sample and require a matching stopped result and idle before rotating. Keep provider defaults for temporary or budget-off chats and when another process owns the saved session lock. Report headroom against the smaller of the configured window and verified native capacity.
- Report checked process deltas from native cumulative model counters. Save cumulative model counters in private linkage. On cold resume, require the delta to match the independent main-loop turn report. If full counters are unavailable, count only verified main-loop usage with a partial-usage warning. Otherwise report unknown usage. Do not charge restored thread totals to a new turn in JSON output. Warn that SEN totals/token budgets are partial. Thinking is part of output, not an extra charge. Calculate context fill from latest main request input/effective window, not cumulative billing or children. Hide unknown metrics. Cache rate is that request's cached input share.
- Require stream-json result then session-idle completion. Target Claude Code 2.1.354 with initialize-field receipts; older builds without them cannot start. Revalidate upgrades.
- Require bounded real Claude-main and SEN-parent/Claude-child checks with the intended installed CLI. For Desktop tools, validate in Desktop. Use the cheapest suitable live model. Do not replace installed binaries or global profiles for tests. Distinguish verified SEN capabilities, provider-only behavior, and untested lifecycle behavior.

### Antigravity thread runtime

Explicit `agy/gemini-*` models use the official Antigravity CLI in headless print mode. Reuse the personal native login by symlinking only `$HOME/.gemini/antigravity-cli/antigravity-oauth-token` for the lifetime of the print process. AGY owns login reads, writes, and refresh; SEN does not open or parse the login file; AGY reports authentication failures. Remove only the private link or a local replacement, never the source. Clear leftover private login state when starting a process after a crash. This path uses the default native file location; it does not read keyrings or alternate auth roots.

Run AGY with its own thread-owned HOME and neutral workspace. Do not copy standalone AGY settings, rules, plugins, skills, hooks, projects, or histories. Supply SEN instructions through the generated agent. SEN tools still run in the chat's actual environment.

- Configure only the private, authenticated SEN MCP bridge with eager `exec`, `wait` and `direct_tool` tools. Keep the bearer out of agent instructions and remove the private MCP file when done. Do not use the Gemini API, enterprise auth, or AI credit overages.
- The generated agent excludes default prompt sections and regular AGY tools. AGY may still offer native task and resource tools. Print mode auto-approves permission requests and is not a sandbox. Run it in a saved main, saved worker or Side chat. Without Full Access, warn and continue. A temporary Side cannot change only its effort; choosing another model starts a new AGY session with a [bounded handoff](porting-from-codex.md#side-chats). Its private AGY workspace lasts only while that runtime is open. Warn that AGY built-ins are outside SEN approvals, Guardian, strict Code Mode Only, project trust, and shell or network policy. SEN tools still follow their normal policy. SEN workers can select or inherit AGY with `fork_turns="none"`. Require one ready local thread-owned environment. Each worker uses its own print session, bridge and workspace; never call AGY’s native subagent tools to delegate.
- Set a 30-minute timeout on the private AGY MCP server and cap each outer Code Mode observation at 29½ minutes. Shorter waits, cell execution, and terminal lifetimes are unchanged.
- Set `AGY_CLI_AUTO_COMPACT_OVERRIDE` from the resolved model window (catalog `context_window`, then `max_context_window`), not the backend environment. Use the same configured window (420000 tokens for bundled models) for context display. Assign each print result a local response ID for turn and thread accounting. Publish the last completed inference step's input and cache counts separately from cumulative spending; do not infer missing usage from spending totals.
- Show each AGY text step as its own message, and end it before the next tool call starts. The print result repeats the text of every step; send only what the stream did not already deliver.
- Print accepts text only. Do not expose native manual compaction. Keep one streaming print process per loaded chat. Prewarm saved main chats without submitting input or granting tool access. Reuse the process only if its launch settings and tool definitions match the first turn. Keep healthy processes after local prompt rejection. Reopen the saved native conversation after shutdown, interruption, or a print error, or when the model, effort, or catalog compaction target changes. Do not validate saved SEN input fingerprints. Send new input without replaying the failed turn. If AGY cannot find the saved conversation, fail before sending the prompt and keep the SEN transcript and conversation ID intact. Restore that chat’s AGY workspace before retrying, or start a new chat. Provide portable handoffs without loading an old native conversation.

### Cursor Agent thread runtime

Explicit `cursor-agent/<model>` selects the local Cursor SDK for main chats, Side chats, and SEN children. Reuse the Claude runtime's SEN context, tool router, Code Mode dispatch, sandbox, approvals, process cleanup, and checkpoint path. Keep canonical model IDs and saved transcript readers. Do not start the legacy CLI driver or convert its checkpoints.

- The SEN backend needs Node.js 22.13 or newer and `@cursor/sdk` `1.x` (`>= 1.5.2, < 2.0.0`). Install the latest compatible `1.x` SDK with `npm install --prefix "$HOME/.local/share/sen/cursor-sdk" --ignore-scripts "@cursor/sdk@^1.5.2"`. SEN resolves the ESM entrypoint through Node's package resolver inside the package directory and checks required SDK exports at load time. An absolute `SEN_CURSOR_SDK_ROOT` overrides that trusted install directory. Never load the package from the chat workspace or install it on demand.
- Export `CURSOR_API_KEY` in the SEN backend's environment before it starts. Use it explicitly for local SDK calls. Do not read shell profiles from SEN, inherit the key in tool executions, pass it in arguments, or persist/log it. `cursor login` only explains backend setup; it does not accept a credential. Do not fall back to subscription or cloud execution.
- With `https_proxy` or `HTTPS_PROXY` set, use Node's runtime proxy support (Node 24.14+, 25.4+, or newer). Select HTTP/1.1 before Cursor's model catalog privacy check and retain it for local agents. Apply the same `NO_PROXY` rules as SEN's HTTP client to Cursor SDK destinations, including subdomains and IP subnets. Do not fall back to a direct connection when the proxy fails or the SDK requests HTTP/2 for a destination that requires the proxy. Keep the SEN tool bridge direct on loopback and leave proxy settings for the rest of SEN unchanged. With no HTTPS proxy, leave transport selection to the SDK.
- Use only custom callbacks for the shared authenticated SEN tool bridge. Validate callback discovery before accepting the first prompt. Bind execution only to the active turn. Give the SDK an empty virtual filesystem and no ambient local settings or project MCP; offer only the MCP capability needed for the registered callbacks. Do not expose native shell, file, or subagent tools. The SEN router applies the normal permissions and child gates. Drain or cancel SEN tool work before releasing or replaying a turn. SEN does not retry individual tool calls.
- Default all Cursor models to Code Mode. Use `exec` and `wait` for Code Mode and keep `direct_tool` only for discovering or invoking direct-only SEN tools. Do not list tools for a greeting or duplicate Code Mode schemas in direct-tool discovery.
- Cursor keeps its built-in system prompt. Send SEN base instructions once as labeled context because custom system prompts require account enablement. Use the common path for project and role instructions, skills, queued plaintext context, and supported attachments. Labels do not establish system-prompt precedence.
- Maintain Cursor picker entries manually in [`external_models.json`](../codex-rs/models-manager/external_models.json). Verify changes against the authenticated SDK catalog; do not auto-discover picker entries.
- Validate model parameters and effort against the authenticated SDK catalog at runtime, not during picker startup. Reject unsupported selections rather than silently dropping parameters. Preserve normal-speed defaults.
- Update context estimates and reminders after each completed model call, including during a turn. Count each completed model call once toward cumulative usage, including calls before an interrupted or retried run. Use the latest request for context and the SDK run total only to fill gaps in the count. Compare that input with the configured SEN context window when available. It is a display reference, not a Cursor-reported limit or a compaction setting. Cursor throughput remains unavailable.
- Keep the local agent for warm follow-ups. Store its SDK state in private thread storage under the native ownership lock. Cold resume uses the same Cursor model, local agent and SDK checkpoint, and sends only input that follows the saved input count. Do not enable native history forks. Saved transcripts remain readable. Thread deletion removes the private store; ephemeral chats keep it temporary. Cancellation must stop the owned SDK process and its dependent work before releasing linkage.
- Close the SEN turn on Cursor's `turn-ended` update, but keep the native checkpoint unconfirmed until the SDK returns a verified result. Do not set a deadline while the chat is idle. On orderly shutdown, briefly drain a pending result under the ownership lock. Leave the checkpoint unconfirmed without a matching result and input receipts. On a follow-up, wait at most 60 seconds for the previous result. If it does not finish, stop the old helper and recover the same private SDK store before submitting the new input. Warn, keep the previous answer, and never replay the previous prompt. Do not submit the new input if cleanup is uncertain.
- Report SDK reconnection attempts, not quiet tool waits. Match each steering acknowledgement to its run and submission. Never resend an uncertain steer. Enable SDK transport and stall retries. Do not replay after steering submission or while a context reset is pending. Otherwise, when transport recovery fails during an active turn, automatically send the original request with a recovery note after draining the old tool work and backing off. The note tells the agent that earlier tool actions may already have taken effect and lets it decide what remains. Do not infer or enforce tool idempotency. Reuse an idle SDK helper; if it exited, reopen the same saved agent. Keep normal permissions. Tool actions and their effects can still repeat. Explicit Stop cancels replay. Configuration, authentication, usage, checkpoint, and tool-bridge errors still surface.
- Reopening a saved chat does not itself replay historical inputs or turns stopped by the user. Reopen an unconfirmed saved agent on new input without preempting a live owner. Claude recovery and successful Cursor checkpoint validation are unchanged.

## Implementation Reference

```mermaid
flowchart TD
    V["Derived View: ModelPreset &amp; UI<br/>model/list + [model_picker_visibility]"]
    R["Route: [external_models.'&lt;canonical-slug&gt;']<br/>slug -&gt; optional provider ID"]
    C["Catalog: ModelInfo (keyed by slug)<br/>model_catalog_json | Gemini bundled | remote /models + bundled fallback"]
    P["Provider / Runtime<br/>[model_providers.&lt;id&gt;]<br/>or NativeRuntime (claude-code/..., cursor-agent/..., agy/...)"]

    V -->|"projects &amp; filters by slug"| C
    V -->|"reads provider binding"| R
    R -->|"binds slug -&gt; provider ID"| P
    C -->|"selected by provider config"| P
```

| Identifier | Where it lives | Accepted as input? | Durable identity / wire behavior |
| :--- | :--- | :--- | :--- |
| **Canonical `slug`** (e.g. `accounts/fireworks/models/glm-5p3`, `gpt-6-luna`) | `ModelInfo.slug`, `ModelPreset.model` | Yes | Persisted in `SessionMeta` / `TurnContext` and used as `[model_picker_visibility]` key; usually sent on the wire, unless translated by provider wire logic (e.g. Fireworks `ultrafast`) |
| **`display_name`** (e.g. `GLM 5.3`, `GPT-6-Luna`) | `ModelInfo.display_name` | No | UI/picker/status-line display label only |
| **`model_provider`** (e.g. `openai`, `fireworks`, `gemini`, `lab`) | `[model_providers.<id>]`, optional binding in `[external_models]` | Yes (default or override; overridden by bound route) | Persisted in `SessionMeta.model_provider`; together with canonical `slug`, defines the saved HTTP conversation identity |
