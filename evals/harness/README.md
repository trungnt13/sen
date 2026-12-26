# SEN harness calibration

From the repository root on Linux x86-64, use uv, Git, curl, Docker Engine with
Compose v2, and a Linux SEN or upstream Codex CLI with its matching
`codex-code-mode-host`. Upstream runs were checked with Codex CLI 0.180.0.
Use a dedicated local Docker daemon. Do not mount a personal SEN home.
Use the results for local comparisons only.

```sh
evals/harness/run --prepare
evals/harness/run --check
# After checking controls, set JEV_API_KEY outside the command and use your Codex login.
evals/harness/run
# Compare against the fixed control on one model.
evals/harness/run --tasks deepswe --models gpt-6.2-sol \
  --configs fixed-medium.toml sen-optimized.toml
```

## Configuration

The default is [SEN Optimized](sen-optimized.toml): standard tier, adaptive
System1 effort (Medium fallback), and one direct child at a time, inheriting the
model. [Seven tasks](tasks.toml) × two models (Terra, Sol) × two rounds = 28
attempts. System1 uses JEV `jev-latest` via `JEV_API_KEY`.
[Fixed Medium](fixed-medium.toml) is the Medium-effort control with System1 and
delegation off. [OpenAI Decisions](openai-decisions.toml) is an optional selector
comparator using `gpt-6-luna` instead of JEV. `jev-latest` can change. To pin
it, copy SEN Optimized and set `system1.profiles.jev.model` to a versioned JEV
model. Record the model, config hash and binary hashes with the results.

`--configs FILE [FILE ...]` takes absolute paths or paths relative to `evals/harness/`.
The first file is the reference. To compare files, select one model and one binary.
Each file replaces the full configuration. Keep the OpenAI provider, file store
and shell exclusions. Disable web search, apps and memories. Omit custom roles. For
[System1](../../docs/porting-from-codex.md#system1), keep the selector key
excluded from the shell environment and keep diagnostics enabled. Use Sol or
Terra: bundled Luna lacks live effort updates. The profile name does not imply
a measured improvement.

The `golden` group is the small suite for frequent comparisons, one task per
duration. It currently holds csstree (about 4 minutes) and biped (10–14 minutes)
at Medium effort. The long task is not chosen yet. Run it with:

```sh
evals/harness/run --tasks golden --configs fixed-medium.toml \
  --models gpt-6.1-terra gpt-6.2-sol --repeats 3 --timeout 2700
```

To isolate reasoning effort on the golden tasks, keep delegation off and compare
Fixed Medium, [Fixed Low](fixed-low.toml) and [System1 Low–Medium](system1-low-medium.toml).
The adaptive profile uses JEV 1.14.0 with `JEV_API_KEY`. Only this profile
enables diagnostic capture. Its time includes capture, selection and inference.
It falls back to Medium. Check selector acceptance before interpreting results.

```sh
evals/harness/run --oauth --tasks golden --models gpt-6.2-sol \
  --configs fixed-medium.toml fixed-low.toml system1-low-medium.toml \
  --repeats 6 --timeout 2700 --jobs 4
```

Tasks target a 40–50% pass rate with upstream Codex. The screens so far have two
or three graded attempts per model, too few to establish that rate.

[Compact Tools](compact-tools.toml) adds only inline `developer_instructions`
to Fixed Medium. It asks for shorter calls, independent reads in batches,
mechanical steps in one call, reuse of findings and fewer polls. Compare the
combined strategy, not individual effects, with three trials per task and profile:

```sh
evals/harness/run --oauth --tasks golden deepswe --models gpt-6.2-sol \
  --configs fixed-medium.toml compact-tools.toml --repeats 3 --timeout 2700 --jobs 4
```

Check passes per task before comparing elapsed time and token usage. A shorter
failed attempt is not a speedup. OAuth reports usage, not billed cost.

The default 900-second agent deadline excludes provisioning and grading.
`--timeout 2700` raises it for every selected task in that invocation. To select a
subset, use `--tasks terminal`, `science`, `deepswe` or individual names.
Pin a release with `--candidate /path/to/codex`. For upstream Codex, use Fixed
Medium and stage the release's `codex-code-mode-host` next to `codex`. For a paired
binary comparison add `--baseline /other/codex --models gpt-6-luna`.

## Authentication

Inference defaults to the Codex ChatGPT login at `$CODEX_HOME/auth.json`
(default `~/.codex/auth.json`); `--oauth` requests it explicitly. The access token
must outlast the attempt; the runner does not refresh it or modify your login.
Use `--env NAME` with a scoped OpenAI API key to opt out of OAuth. Do not combine
`--oauth` and `--env` or set `SEN_EVAL_AUTH` for this suite.

The JEV selector needs `JEV_API_KEY` in either mode. The OpenAI Decisions
comparator uses `OPENAI_API_KEY` with OAuth inference, or reuses the inference
key named by `--env NAME` in API-key mode. Fixed Medium needs no selector key.

## Preparation and isolation

- **Online preparation only.** Git tracks [task definitions, graders and
  solutions](tasks/PROVENANCE.md), not large external inputs. `--prepare`
  fetches missing SGLang and Participle snapshots from GitHub (~21 MB) and
  four [ChampSim traces](tasks/microarch-modeling/NOTICE) from Zenodo (~335 MB).
  It also fetches most CSSTree and Biped task files from GitHub (~1.5 MB).
  Each task pins its inputs in `task.toml`. Preparation verifies new and
  cached inputs before building. You can copy these ignored files from another
  prepared checkout to the same paths. Remove a bad cache file before retrying.
  Do not upload Docker images or private results.
- Preparation syncs the hash-locked Harbor environment and builds fourteen task
  images and Harbor's egress sidecar. Python dependencies are version locked;
  apt inventories are checked for drift, not mirrored. A clean rebuild needs
  access to the pinned base images and packages. If a package disappears or
  an inventory changes, review the upstream change rather than bypassing checks.
- **Offline controls and grading.** Docker network mode is `none`. Each
  control must produce its expected reward (no-op 0, oracle 1). Check
  verifier logs for setup failures before interpreting results. Only oracles
  receive reference solutions. Hidden tests run in separate verifier images.
  DeepSWE grades committed patches, not the dirty working tree.
- **Live runs.** Harbor permits `api.openai.com` for API-key inference or
  `chatgpt.com` for OAuth, plus the endpoint of the configured System1 selector
  when enabled (`api.typesafe.ai` for JEV, `api.openai.com` for Decisions).
  A second packet filter permits only the host-resolved IPv4 destinations on
  TCP 443 and blocks Docker DNS. The runner probes unrelated destinations,
  validates endpoint TLS before starting SEN and denies egress before grading.
  No implicit image builds or pulls are allowed. Re-run preparation after
  changing inputs, dependencies, Docker daemon or images. Do not prepare
  concurrently with an evaluation.

## Adding a task

1. Add the licensed Harbor task under `tasks/`, document [provenance](tasks/PROVENANCE.md),
   and register its directory in `local` and a group in [tasks.toml](tasks.toml).
   Follow an existing task for separate offline environment and verifier images.
2. Declare any external inputs in the task’s `task.toml`. The [shared loader](../infra/sources.py)
   needs no task-specific code:
   - **Git:** follow [SGLang](tasks/sglang-qwen-burst/task.toml). Set `repository_url`,
     the full `base_commit_hash` and `starter_sha256` under `[metadata]`. Hash
     `git cat-file --batch-all-objects --batch | sha256sum` in a fresh repository
     containing only the reviewed commit and tree (fetch with `--depth=1 --no-tags`).
     This pins the objects, not Git’s choice of compression. Use the same
     [Dockerfile block](tasks/sglang-qwen-burst/environment/Dockerfile) to restore
     `starter.pack` at `BASE_COMMIT` without a remote or history.
   - **Files:** follow [microarch](tasks/microarch-modeling/task.toml). For each
     `[[metadata.downloads]]` entry set a task-relative `path`, `url` and
     `sha256`. Ignore the downloaded paths in `.gitignore`.
3. Stage the task files, then from `evals/harness` refresh the tracked inventory
   with `git ls-files -z tasks | xargs -0 sha256sum > sources.sha256`. Review the
   diff, run `./run --prepare`, then `./run --check --tasks NAME`. Confirm a
   genuine grading failure for the no-op and a passing oracle before live runs.

## Audit

Keep `results/` private. Each run has a plan (settings, binary/helper and
config hashes, prepared inputs and image IDs), HTML report and one directory
per attempt. SQLite stores summaries in `results/evals.db`. Review:

- `agent/sen-events.jsonl`: sanitized CLI events streamed to the host.
  `agent/sen-tools.jsonl`: supplemental root rollout calls captured at agent
  end, including normal deadline expiry. No raw command outputs. Text fields
  are limited to 8 KiB and rollout capture to 16 MiB. Check capture status in
  `result.json`; incomplete evidence is flagged independently of reward.
- `environment-network.jsonl` and `tests-network.jsonl`: phase policies
  and probe results. Each role also has a Compose override.
- `artifacts/`: Harbor's submitted files or patch. `verifier/`: isolated
  grading output and reward, if produced. No submission or reward may exist
  when a task stops early. Never treat a timed-out solution as an on-time pass.

The runner sends credentials over stdin and excludes keys from tool environments.
OAuth's temporary auth file omits the original ID and refresh tokens. Use only
trusted tasks and binaries: code in the task container can access the temporary
credentials. System1 sends bounded task and conversation evidence to its selected
provider; use only data you are authorized to send there. Redaction, credential
scans and isolation reduce risk but are not a security boundary against
malicious code in the CLI's own container. Supplemental rollouts can be tampered with; abrupt host or container
loss can interrupt collection. Review the submitted changes against the
[starter](tasks/) and verifier evidence, not just the recorded score.

See [shared metrics](../system1/README.md#shared-behavior-metrics) and
[rates](../infra/models.toml). The report shows root usage and System1 decisions;
cost estimates omit child agents and selectors. For JEV, check coverage and
multiply reported selector input tokens (including warmups) by the
[model rate](https://docs.typesafe.ai/models). Do not add selector time to agent time. OAuth runs do not report
estimated USD and do not accept `--rates`. Missing usage is not zero cost.
To resume a stopped run, repeat its options with `--resume RUN_ID`. Missing
and error slots can incur charges. Never resume a running job.

The earlier public-network calibration is **not an offline baseline**. Two
rounds screen for difficulty, not the underlying pass probability.
