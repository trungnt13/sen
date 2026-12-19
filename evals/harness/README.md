# SEN harness calibration

From the repository root on Linux, use uv, Docker Compose, and a Linux SEN
binary on PATH with its matching `codex-code-mode-host`. Use a scoped
`CODEX_API_KEY` set outside the command. Only run trusted tasks: the task
container has access to that key. Do not mount a personal SEN home.

```sh
evals/harness/run --check --jobs 3
evals/harness/run --env CODEX_API_KEY --jobs 3
```

[Five pinned tasks](tasks.toml) × Luna, Terra and Sol × two rounds = 30 attempts.
[Fixed Medium](fixed-medium.toml), standard tier, System1 and delegation off.
The local 900-second agent deadline excludes setup and grading; these are
not official leaderboard scores. Use `--tasks terminal science` to run only the
four Harbor packages from Terminal-Bench 4.1 and Terminal-Bench Science.
For VPP, the runner pins the task’s original CPU PyTorch 2.6.0 in the second
install step as well, so dependency resolution cannot upgrade it past Megatron
compatibility. It limits each of the two training ranks to one OpenMP/MKL
thread. These changes apply to both Dockerfiles in a run-local copy only.
The prompt, training code and grading logic are unchanged.

On DeepSWE only the provider host is added during execution. DeepSWE grades
committed patches in a separate environment.

- `--check` runs each no-op and reference once without provider access.
  Expect no-op failure and reference success. Check verifier logs for setup
  failures before interpreting scores.
- Select `--tasks terminal`, `--tasks science`, `--tasks deepswe` or individual task names.
  Use `--candidate /path/to/codex` to pin a release. To compare binaries or
  configs, pass one model as described in the [shared options](../system1/README.md).
- To continue a **stopped** run, repeat its command with `--resume RUN_ID`.
  Completed passes, failures and timeouts are retained. Missing and error
  attempts run again and can incur charges. Never resume a running job.
- Keep `results/` private. Open `results/RUN_ID/report.html` for per-task scores.
  SQLite stores the attempts in `results/evals.db`. [Rates](../infra/models.toml)
  estimate API equivalent cost, not invoices. Timeout counters when available
  are partial metadata only; missing counters do not mean zero cost.

With two trials, one pass already means 50%. The strict below-50% screen for
each model accepts only tasks with zero passes across all six attempts. VPP and
AMR are retained exceptions: each had one pass in six. Review
timeouts and verifier evidence separately: zero passes do not establish that
a task distinguishes harnesses or that its true success rate is below 50%.

See [shared behavior metrics](../system1/README.md#shared-behavior-metrics)
for verifier check counts, cache and context usage, step distributions,
tool failures and quiet polling costs.
