# SEN benchmark runner

Use this runner to compare configurations, models or SEN builds on the same
[engineering tasks](tasks.toml). The results are for local comparisons only.

## Run a benchmark

Use Linux x86-64 with uv, Git, curl, Docker Engine and Compose v2.
Use a dedicated Docker daemon. Install the Linux SEN CLI and its matching
`codex-code-mode-host` in the same directory. Do not mount your personal SEN home.

1. From the repository root, run `evals/harness/run --prepare`.
2. Run `evals/harness/run --check`. Check the [control results](#preparation-and-isolation).
3. Set `OPENAI_API_KEY` in your environment. Use a key with limited access.
   Use `--env NAME` to select one host variable, for example `--env BENCHMARK_KEY`.
   The runner sends only its value to SEN. Do not put the key in the command
   or configuration. Unset `SEN_EVAL_AUTH` before the run.
4. Select the tasks and the settings for the run.

```sh
# Run the default benchmark.
evals/harness/run --env OPENAI_API_KEY

# Run one task with one model and one configuration.
evals/harness/run --env OPENAI_API_KEY --tasks deepswe --models gpt-6.2-sol \
  --configs sen-optimized.toml --repeats 1

# Compare two configurations. Two rounds give four attempts on this task.
evals/harness/run --env OPENAI_API_KEY --tasks deepswe --models gpt-6.2-sol \
  --configs fixed-medium.toml sen-optimized.toml --repeats 2
```

## Choose a configuration

If you omit `--configs`, the runner uses [Fixed Medium](fixed-medium.toml).
The default run has five tasks, three models (Luna, Terra and Sol) and
two rounds. This gives 30 attempts.

| Setting | Fixed Medium | [SEN Optimized](sen-optimized.toml) |
| --- | --- | --- |
| Reasoning | Fixed Medium | System1 selects Low to XHigh within model limits. The fallback is Medium. |
| Delegation | Off | One direct child at a time. The child uses the parent model by default. |
| Service tier | Standard | Standard |
| Code Mode and tool search | SEN and model defaults | SEN and model defaults |

Both configurations use Full Access inside a new task container.
Each attempt has a separate SEN home. Web search, apps and memories are off.
The name “Optimized” does not indicate a measured improvement.
To measure one feature, change only that feature in a copy of the configuration.

### Select the comparison

Change only one of these variables per comparison:

- **Configuration:** Use `--configs FILE [FILE ...]` with one model and one
  binary. The first file is the reference. Each file replaces the full
  configuration. Use absolute paths or paths relative to `evals/harness/`.
- **Model:** Use `--models NAME [NAME ...]` with one configuration and one binary.
- **Binary:** Use `--baseline /old/codex --candidate /new/codex` with one
  model and one configuration. For a single build, use `--candidate` alone.
  The default is `codex` on `PATH`.

Use `--tasks` with task names or groups (`terminal`, `science`, `deepswe`).
Use `--repeats` for the number of rounds and `--jobs` for parallel attempts.
Use one job for timing comparisons. The default `--timeout 900` applies
to agent execution only. It excludes setup and grading.

### Use a custom configuration

Copy either TOML file. You can change `model_reasoning_effort`, `service_tier`,
`diagnostic_log_capture`, `[features]`, `[agents]` and `[system1]`.
Do not add role tables. Keep the shell exclusions and the settings for
web search, apps and memories. Use the OpenAI provider and file credential store.

For [System1](../../docs/porting-from-codex.md#system1), use the built-in
`decision_api` profile or a custom OpenAI profile with the default endpoint.
For a custom profile, set `api_key_env = "OPENAI_API_KEY"` regardless of the host variable name.
Keep diagnostics, step model switching and effort overrides on.
Use one key with access to Responses and Decisions. Select a root model
that supports effort changes, such as Sol or Terra. The bundled Luna model
can select the effort but cannot change its own effort during a turn.

Check **System1 · root thread** in the report for accepted decisions.
The report flags missing or rejected decisions. Usage and cost estimates
exclude child agents and Decisions. The default rates apply to the standard tier.

## Preparation and isolation

### Prepare the images

Git stores the [task definitions, graders and solutions](tasks/PROVENANCE.md).
Each `task.toml` identifies the external inputs. The runner downloads missing
SGLang and Participle snapshots from GitHub (about 21 MB). It also downloads
four [ChampSim traces](tasks/microarch-modeling/NOTICE) from Zenodo (about 335 MB).

You can copy cached inputs from another prepared checkout to the same paths.
The runner verifies all inputs before it builds the images. If verification
fails, remove the incorrect file before you try again.

The runner installs the specified Python packages. It builds ten task images
and one Harbor container image for network control. It checks the apt package
lists but does not keep copies of the packages. If a package changes or becomes
unavailable, review the change. Do not bypass the checks.

Run `--prepare` again if the inputs, dependencies, Docker daemon or images change.
Do not prepare images during an evaluation. Do not publish images or private results.

### Check the controls

The controls and graders use Docker network mode `none`. The no-op control
must score 0. The oracle must score 1. Check the verifier logs for setup
errors. Only the oracle receives the reference solution. Hidden tests run
in separate verifier images. DeepSWE grades committed changes only.

### Restrict network access

During agent execution, Harbor permits only `api.openai.com`. The host
resolves the name. A packet filter permits only TCP port 443 at that IPv4
address. It blocks Docker DNS. The runner checks TLS and verifies that other
destinations are not accessible. It blocks external traffic again before grading.
The runner does not build or download images during a benchmark.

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
   genuine grading failure for the no-op and a passing oracle before you run SEN.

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

The CLI receives the key over stdin, not in command arguments or a key file.
Tool environments exclude it. Redaction, credential scans and isolation reduce
risk but are not a security boundary against malicious code in the CLI's own
container. Supplemental rollouts can be tampered with; abrupt host or container
loss can interrupt collection. Review the submitted changes against the
[starter](tasks/) and verifier evidence, not just the recorded score.

See [shared metrics](../system1/README.md#shared-behavior-metrics) and
[rates](../infra/models.toml). Missing usage is not zero cost. To resume a
stopped run, repeat its options with `--resume RUN_ID`. The runner repeats
missing attempts and attempts with errors. Do not resume an active run.

The earlier public-network calibration is **not an offline baseline**. Two
rounds screen for difficulty, not the underlying pass probability.
