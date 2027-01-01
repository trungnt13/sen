# SEN System1 evaluation

Keep this suite separate from the [harness](../harness/README.md) and its
`golden` group. Each suite has its own Fixed Medium control. For host performance
use [V8](../v8/README.md); for package memory and latency use
[Footprint](../footprint/README.md).

Compare one change at a time: **binary**, **model** or **SEN config**. Run from
`evals/system1/` with uv and Docker Compose on Linux. [The launcher](run)
syncs the shared Python 3.14.11 `.venv` from the [hash-locked requirements](../infra/requirements.txt).
Harbor starts fresh containers. First use downloads tasks and images.

```sh
# Check all ten graders without SEN or a provider. Expect nop to fail and oracle to pass.
./run --check

# Use your Codex login and set JEV_API_KEY outside the command.
./run --tasks session-window-debug

# Same binary from PATH; compare the fixed control to the adaptive profile.
./run --configs fixed-medium.toml sen-optimized.toml --tasks quick
```

- Supply a Linux CLI with its matching `codex-code-mode-host` beside it. Use
  immutable builds. The runner records both hashes and the config hash.
- Default: `gpt-6.1-terra` at standard tier with adaptive System1 effort
  (Medium fallback) via [SEN Optimized](sen-optimized.toml).
- [Fixed Medium](fixed-medium.toml) is the Medium-effort control with System1
  off. [Fixed High](fixed-high.toml) remains available for comparisons with the
  previous baseline. [OpenAI Decisions](openai-decisions.toml) is an optional selector comparator.
- Use `--models NAME [NAME ...]` for other SEN models. An explicit
  `--configs FILE [FILE ...]` replaces the full default config. The runner
  passes model names through to SEN. Provider endpoints must be reachable
  inside Docker; external runtimes also need their executables in the image.

To update dependencies, from `evals/infra`, edit [pyproject.toml](../infra/pyproject.toml), run
`uv export --upgrade --no-emit-project --no-annotate -o requirements.txt`
and review the pins. Commit the export, not the local `uv.lock`.

## Authentication

See [shared authentication and selector settings](../infra/README.md#authentication-and-selectors).
SEN runs unsandboxed inside the task container. Task networks can allow public internet access.

Use `--env OPENAI_API_KEY` or `--env CODEX_API_KEY` for API inference. Custom
configs can repeat `--env NAME` to forward variables by name. This suite
also accepts `SEN_EVAL_AUTH` pointing to a temporary access-only auth file
without a refresh token. Do not combine `--oauth` with either alternative.

With a custom inference route, pass the separate
selector key explicitly (`--env SEN_EVAL_DECISIONS_KEY`). The runner will not
send your default login to a custom inference route. With a login, use a
separate selector variable, not `OPENAI_API_KEY` or `CODEX_API_KEY`, to avoid
enabling paid inference.

## Tasks and budget

[The manifest](tasks.toml) pins three Terminal-Bench 4.0.0 tasks (event processing,
warranty claims, phonology) and two Terminal-Bench Science 7.0.1 tasks (wave
localization, foraging). They retain their original environments and graders.

The five [SEN tasks](tasks/) use Python 3.14. The runner copies [shared Harbor
files](tasks/_base/) then overlays each task once in `results/<run>/tasks/<name>/`.
Use that directory for standalone Harbor runs. Agents receive the starter and
prompt, never the grader or reference. To add a task, register it in the manifest
and supply `instruction.md`, `environment/solution.py`, `solution/reference.py`
and `tests/check.py`. Override shared files only where needed.

| Task | Main constraint |
| --- | --- |
| [Accelerator](tasks/accelerator-codesign/instruction.md) | Find the exact minimum cycle count for a batch sharing one chip and five tile slots. |
| [IR optimizer](tasks/tiny-ir-optimizer/instruction.md) | Reduce instruction count and compile representable fixed-width functions with one register product per output. |
| [Ledger](tasks/fragmented-ledger/instruction.md) | Resolve historical ownership and voids under skew within a SQLite instruction budget. |
| [Job pool](tasks/concurrent-job-scheduler/instruction.md) | Find a minimum deadlock witness when a job can wait for any of several alternatives. |
| [Transactions](tasks/transactional-config/instruction.md) | Page through 64 concurrent snapshots and detect range conflicts within 8 MiB of extra memory. |

Omit `--tasks` for all ten. Select `public` for Terminal-Bench, `private` for the
five SEN tasks, individual names or `quick` (session windows, IR, transactions).
Here `private` means custom, not confidential. No separate task download is
needed for the SEN tasks. Defaults: `--jobs 1 --repeats 1 --timeout 180`.
The timeout covers agent execution. Setup, measurement (separate 60 s limit)
and verification are outside it. Use one job for timing. Parallel jobs can
compete for resources and provider limits. One attempt is a regression screen.

## Calibrate difficulty

Use the five custom tasks with equal attempt counts. Keep the binary,
task checksums, provider and budget fixed within each comparison. Record the
deadline and concurrency with the score.

```sh
./run --candidate /path/codex \
  --tasks private --repeats 4 --jobs 5
```

Target **30–40% on-time passes** across the five tasks at the default
180 seconds (6–8 of the 20 attempts above). This is a calibration target,
not a pass threshold for a candidate. A correct artifact from a timed-out
attempt does not count as an on-time pass. Report those grades separately
to distinguish speed from correctness. Use `--timeout 300` for a separate
longer run.

Report every attempt, including timeouts. Do not mix task revisions, retry
only failures, or score infrastructure errors as evidence of difficulty.
A small calibration run is not an estimate of general capability.

## Compare System1 policies

Use the same binary and inference model. Keep baseline effort, selector profile,
cadence and bounds identical for the two adaptive configs unless one of them is
the variable under comparison. Enable `diagnostic_log_capture` at the top level
in all files. For adaptive variants, set `enabled = true` under `[system1]` and
configure the required
[features and profile](../../docs/porting-from-codex.md#system1).
Specify the effort descriptions explicitly if the binary defaults have
changed. The runner checks hashes, not semantic equivalence.

With OAuth inference, set both `JEV_API_KEY` and `OPENAI_API_KEY` for this
selector comparison:

```sh
./run --candidate /path/codex --models MODEL \
  --configs sen-optimized.toml openai-decisions.toml fixed-medium.toml \
  --tasks quick --repeats 3
```

This gives 27 trials. The first variant is the reference. For a five-way
comparison add fixed High and XHigh configs and use five repeats. Each
round shuffles tasks. Per task, a random initial variant order rotates by
one each round. Each variant occupies each launch position once per full
cycle. Only a serial run guarantees execution in that order.

## Reading results

Open the printed `results/<run>/report.html`. SQLite indexes the current attempt per slot
in `results/evals.db` (table `attempts`, keyed by run, task, repeat and
variant). Position is zero-based. Harbor keeps raw trials in the run directory.

- On-time success requires full reward and completion before the deadline.
  Artifact pass rates use valid grades, including submissions from timed-out
  attempts. Ungraded attempts are not failed artifacts. Permission issues are
  separate observations: a denied operation can be followed by a successful
  alternative. Absence of a reported denial does not prove access was available.
  Infrastructure errors, explicit model reroutes, measurement errors and
  degraded selection flag the comparison and give a nonzero exit. Raw grades remain visible.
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
  Only `system1.applied` lists actual effort changes. Cross-check these against
  `agent_result.metadata.behavior.effort_changes`: each entry gives the number
  of completed responses so far, the rollout record type and the effort.
  A `turn_context` records the runtime setting; a `response_item` records a
  harness-authored configuration update. Neither proves how the provider
  executed the request.
  Native selection alone does not confirm application. Completed native turns count for outcomes.
  Unpaired records or a lack of accepted or native decisions flag a completed trial.
  Agent timeouts stay in pass rates even if no selector log was collected.
  An immediate return undoes a raise on the next logged decision; cadence
  skips are invisible. Step latency includes unsuccessful decisions, excludes
  warmups and is already part of agent time. Warmup can overlap step execution.
  Do not add either duration to agent time. With a binary that records Decisions
  usage, `metered` counts HTTP attempts with reported input and output totals.
  Selector `usage` sums those totals across steps and warmups. Check coverage
  against `requests + warmups` and missing records before pricing the selector
  separately. Unknown cache detail is not evidence of zero cache hits. HTTP
  attempts are not invoices.
- The CLI can emit zero reasoning tokens for missing usage details. Retain the
  raw count, but show ambiguous zeros as unknown and suppress affected medians
  and paired token differences.
- Estimated USD uses reported turn usage, not invoices. Helper calls and retries
  can be missing. Set `--rates INPUT CACHED WRITE OUTPUT` in USD per million for
  one model or add per-model rates to [models.toml](../infra/models.toml).
  OAuth runs do not report estimated USD and do not accept `--rates`. Unknown
  costs suppress totals.
- Added lines and change in summed function cyclomatic complexity (Lizard) are
  review signals, not quality scores. They cover visible Python files under
  `/app` smaller than 1 MB, including comments in the line count. Compare only
  correct solutions to the same coding task.

See [shared behavior metrics](../infra/README.md#shared-behavior-metrics) for step, tool and verifier counts.
System1 runs the [collector](../infra/steps.py) inside the container. SQLite
metadata retains per-step labels, flags and counts, not arguments or outputs.
Timeouts use the observed prefix. Without Python 3 or response usage records,
step metrics are unavailable.
