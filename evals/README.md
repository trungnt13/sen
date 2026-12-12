# SEN evals

Compare one change at a time: **binary**, **model** or **SEN config**. Run from
`evals/` with uv, Python 3.14 and Docker Compose on Linux. Harbor starts fresh
containers. First use downloads tasks and images; allow extra time and disk space.

```sh
# Check the public graders without SEN or a provider. Expect nop to fail and oracle to pass.
uv run --locked run.py --check --tasks public

# Compare the previous release to a build. Set CODEX_API_KEY outside this command.
uv run --locked run.py --baseline /old/codex --candidate /new/codex \
  --env CODEX_API_KEY --tasks session-window-debug

# Same binary from PATH; compare two isolated configs, e.g. System1 off vs on.
uv run --locked run.py --configs /path/off.toml /path/on.toml \
  --env CODEX_API_KEY --env DECISION_API_KEY --tasks quick
```

- Supply a Linux CLI with its matching `codex-code-mode-host` beside it. Use
  immutable builds. The runner records both hashes and the config hash.
- Default: `gpt-6.1-terra`. Use `--models NAME [NAME ...]` for other SEN models.
  Use a dedicated `--configs FILE` for providers or System1. The runner passes
  model names through to SEN. Provider endpoints must be reachable inside Docker;
  external runtimes also need their executables in the image.
- **Only run trusted tasks with scoped credentials.** SEN runs unsandboxed inside
  the task container. Task code can access the config and credentials. No personal
  SEN home is mounted. Repeat `--env NAME` for the variables the config uses, or
  point `SEN_EVAL_AUTH` at a temporary access-only auth file without a refresh token.
  Keep credentials, trial directories and reports private.

## Tasks and budget

[The manifest](tasks.toml) pins three Terminal-Bench 4.0.0 tasks (event processing,
warranty claims, phonology) and two Terminal-Bench Science 7.0.1 tasks (wave
localization, foraging). They retain their original environments and graders.

The other five are private Python 3.14 Harbor tasks: hardware/software co-design,
IR optimization, SQLite repair and query optimization, concurrent scheduling and
nested transactions. Put each task directory under `~/.local/share/sen/evals/tasks/`
or use `--private-dir PATH`. The public checkout contains names only.

Omit `--tasks` for all ten. Select `public`, `private`, individual names or
`quick` (session windows, IR, transactions). The runner fails before starting if
selected private tasks are missing. Defaults: `--jobs 4 --timeout 300` (seconds per
agent, not setup or verification). Use `--jobs 1` for less timing interference.
Task order is shuffled; variant launch order alternates. One attempt per pair
is a regression screen, not an official leaderboard result or a speed guarantee.

## Reading results

Open the printed `results/<run>/report.html`. SQLite stores one row per attempt
in `results/evals.db`; Harbor keeps raw trials in the run directory.

- Only full reward passes. Timeouts count as failures; infrastructure errors make
  success incomplete. Compare median agent time only on tasks all variants pass.
- Estimated USD uses reported turn usage, not invoices. Helper calls and retries
  can be missing. Set `--rates INPUT CACHED WRITE OUTPUT` in USD per million for
  one model or add per-model rates to the manifest. Unknown costs suppress totals.
- Added lines and change in summed function cyclomatic complexity (Lizard) are
  review signals, not quality scores. They cover visible Python files under
  `/app` smaller than 1 MB, including comments in the line count. Compare only
  correct solutions to the same coding task.
