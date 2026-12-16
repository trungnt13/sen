# SEN System1 evaluation

Compare one change at a time: **binary**, **model** or **SEN config**. Run from
`evals/system1/` with uv, Python 3.14.10 and Docker Compose on Linux. Harbor starts fresh
containers. First use downloads tasks and images; allow extra time and disk space.

```sh
# Check all ten graders without SEN or a provider. Expect nop to fail and oracle to pass.
uv run --locked run.py --check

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

The five [SEN tasks](tasks/) use Python 3.14. Harbor gives the agent only
the starter environment and prompt, not the reference solution or grader.

| Task | Main constraint |
| --- | --- |
| [Accelerator](tasks/accelerator-codesign/instruction.md) | Find the exact minimum cycle count for a batch sharing one chip and five tile slots. |
| [IR optimizer](tasks/tiny-ir-optimizer/instruction.md) | Reduce instruction count and compile representable fixed-width functions with one register product per output. |
| [Ledger](tasks/fragmented-ledger/instruction.md) | Resolve historical ownership and voids under skew within a SQLite instruction budget. |
| [Job pool](tasks/concurrent-job-scheduler/instruction.md) | Detect dependency cycles across independent jobs, cancellation and eager starts. |
| [Transactions](tasks/transactional-config/instruction.md) | Preserve nested rollback, inheritance and ordered notifications. |

Omit `--tasks` for all ten. Select `public` for Terminal-Bench, `private` for the
five SEN tasks, individual names or `quick` (session windows, IR, transactions).
Here `private` means custom, not confidential. No separate task download is
needed for the SEN tasks. Defaults: `--jobs 1 --repeats 1 --timeout 300`.
The timeout covers agent execution. Setup, measurement (separate 60 s limit)
and verification are outside it. Use one job for timing. Parallel jobs can
compete for resources and provider limits. One attempt is a regression screen.

## Calibrate difficulty

For a fixed High baseline, set `model_reasoning_effort = "high"` at top
level and `enabled = false` under `[system1]`. Run all five tasks with equal
attempt counts. Keep the binary, task checksums, provider and budget fixed
within each comparison. Record the deadline and concurrency with the score.

```sh
uv run --locked run.py --candidate /path/codex --models gpt-6.1-terra \
  --configs fixed-high.toml --env CODEX_API_KEY --tasks private \
  --repeats 2 --jobs 5 --timeout 180
```

The example measures completion within three minutes. The runner default
is five minutes. A valid artifact saved before an agent timeout still fails
the on-time metric. Keep verifier results and timeouts separate when judging
difficulty: a shorter deadline can penalize speed without testing correctness.

Aim for 50–60% full passes to leave room for improvement and regression.
Report every attempt, including timeouts. Do not mix task revisions, retry
only failures, or score infrastructure errors as evidence of difficulty.
A small calibration run is not an estimate of general capability.

## Compare System1 policies

Use the same binary and model. Keep the provider, baseline effort, selector
profile, cadence and bounds identical for the two adaptive configs. Enable
`diagnostic_log_capture` at the top level in all files. For adaptive variants,
set `enabled = true` under `[system1]` and configure the required
[features and profile](../../docs/porting-from-codex.md#system1).
Specify the effort descriptions explicitly if the binary defaults have
changed. The runner checks hashes, not semantic equivalence.

```sh
uv run --locked run.py --candidate /path/codex --models MODEL \
  --configs previous.toml proposed.toml fixed-high.toml \
  --env CODEX_API_KEY --env DECISION_API_KEY --tasks quick --repeats 3
```

This costs 27 trials. The first variant is the reference. For a five-way
comparison add fixed Medium and XHigh configs and use five repeats. Each
round shuffles tasks. Per task, a random initial variant order rotates by
one each round. Each variant occupies each launch position once per full
cycle. Only a serial run guarantees execution in that order.

## Reading results

Open the printed `results/<run>/report.html`. SQLite stores each attempt
in `results/evals.db` (table `attempts`, keyed by run, task, repeat and
variant). Position is zero-based. Harbor keeps raw trials in the run directory.

- Only full reward passes. Agent timeouts count as failures. Infrastructure
  errors, explicit model reroutes, measurement errors and degraded selection
  flag the comparison and give a nonzero exit. Raw grades remain visible.
  Do not interpret a clean subset as overall improvement.
- For each candidate, pair by task and repeat against variant 0. Exclude a
  pair if either attempt is flagged. Compare pass rate in percentage points
  first, then time, reasoning tokens and cost on mutual passes. Average the
  differences within each task, then across tasks. With at least five contributing
  tasks, show an exploratory 95% percentile interval from 2,000 resamples of
  whole tasks. Repeats are not independent tasks. The suite is small and curated.
- System1 requires diagnostics. `agent_result.metadata.system1` in Harbor's
  `result.json` records root-thread step decisions. Applied and unchanged
  decisions count as accepted. Any nonaccepted decision marks a degraded run.
  The report separates native selections from applied efforts. A selection
  alone does not confirm application. Completed native turns count for outcomes.
  Unpaired records or a lack of accepted or native decisions flag a completed trial.
  Agent timeouts stay in pass rates even if no selector log was collected.
  An immediate return undoes a raise on the next logged decision; cadence
  skips are invisible. Step latency includes unsuccessful decisions, excludes
  warmups and is already part of agent time. HTTP attempts are not invoices.
- The CLI can emit zero reasoning tokens for missing usage details. Retain the
  raw count, but show ambiguous zeros as unknown and suppress affected medians
  and paired token differences.
- Estimated USD uses reported turn usage, not invoices. Helper calls and retries
  can be missing. Set `--rates INPUT CACHED WRITE OUTPUT` in USD per million for
  one model or add per-model rates to the manifest. Unknown costs suppress totals.
- Added lines and change in summed function cyclomatic complexity (Lizard) are
  review signals, not quality scores. They cover visible Python files under
  `/app` smaller than 1 MB, including comments in the line count. Compare only
  correct solutions to the same coding task.
