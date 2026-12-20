# SEN harness calibration

From the repository root on Linux x86-64, use uv, Git, curl, Docker Engine with
Compose v2, and a Linux SEN CLI with its matching `codex-code-mode-host`.
Use a dedicated local Docker daemon and a scoped, low-budget key. Do not mount
a personal SEN home. These are opt-in local runs, not official leaderboard scores.

```sh
evals/harness/run --prepare
evals/harness/run --check
# Paid: supply CODEX_API_KEY outside the command, only after checking controls.
evals/harness/run --env CODEX_API_KEY
```

[Five tasks](tasks.toml) × Luna, Terra and Sol × two rounds = 30 attempts.
[Fixed Medium](fixed-medium.toml), standard tier, System1 and delegation off.
The 900-second agent deadline excludes provisioning and grading. To select a
subset, use `--tasks terminal`, `science`, `deepswe` or individual names.
Pin an installed release with `--candidate /path/to/codex`. For a paired binary
comparison add `--baseline /other/codex --models gpt-6-luna`.

## Preparation and isolation

- **Online preparation only.** Git tracks [task definitions, graders and
  solutions](tasks/PROVENANCE.md), not large external inputs. `--prepare`
  fetches missing SGLang and Participle snapshots from GitHub (~21 MB) and
  four [ChampSim traces](tasks/microarch-modeling/NOTICE) from Zenodo (~335 MB).
  Each task pins its inputs in `task.toml`. Preparation verifies new and
  cached inputs before building. You can copy these ignored files from another
  prepared checkout to the same paths. Remove a bad cache file before retrying.
  Do not upload Docker images or private results.
- Preparation syncs the hash-locked Harbor environment and builds ten task
  images and Harbor's egress sidecar. Python dependencies are version locked;
  apt inventories are checked for drift, not mirrored. A clean rebuild needs
  access to the pinned base images and packages. If a package disappears or
  an inventory changes, review the upstream change rather than bypassing checks.
- **Offline controls and grading.** Docker network mode is `none`. Each
  control must produce its expected reward (no-op 0, oracle 1). Check
  verifier logs for setup failures before interpreting results. Only oracles
  receive reference solutions. Hidden tests run in separate verifier images.
  DeepSWE grades committed patches, not the dirty working tree.
- **Live runs.** Only the pinned OpenAI profile is supported. Harbor filters
  hostnames; a second packet filter limits outbound traffic to the resolved
  IPv4 address on TCP 443, including blocking Docker DNS. The host resolves
  the endpoint. The runner probes unrelated destinations and validates
  endpoint TLS before starting SEN. It denies egress again before grading.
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
   genuine grading failure for the no-op and a passing oracle before paid runs.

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
stopped run, repeat its options with `--resume RUN_ID`. Missing and error
slots can incur charges. Never resume a running job.

The earlier public-network calibration is **not an offline baseline**. Two
rounds screen for difficulty, not the underlying pass probability.
