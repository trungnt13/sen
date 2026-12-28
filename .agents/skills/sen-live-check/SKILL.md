---
name: sen-live-check
description: Validate SEN runtime, UI and bundled data changes. Use for real-provider checks, failure investigations and interactive handoffs.
---

# Live check

For Desktop SSH checks, also use `sen-desktop-ssh-test`.

## Plan

- Before PR review, check runtime, UI and bundled data changes with the verified CLI and Code Mode host. Trace streaming and completion. Confirm bundled changes. Skip inference for prose and tools without runtime effects. Upstream rebases do not require inference by default.
- Select the smallest scenario that exercises the implementation changes and relevant fork interactions. Include the necessary turns and agents. For example, use multiple turns and agents to check cache changes that affect them. State the expected result. Builds, offline checks, and mocks do not replace a required live check.
- Choose the cheapest available compatible model from any provider. Use current prices and include required helper calls. Do not select the interactive model only because it is configured.
- Use the lowest adequate reasoning effort and standard speed. Apply overrides only in isolated test state. Do not change personal defaults.
- Before each run, record model selection evidence and a cost estimate. Set request, turn, time, and supported token limits for that run. Track cumulative usage across runs. Minimize input and requested output.
- Use existing sign-in only as authorized. Necessary checks and retries need no separate spend approval when they use the cheapest compatible model. Earlier standing spend and run limits do not restrict this authorization. Respect later task-specific limits and managed policy.
- When credential reuse is authorized, prefer copying a valid OAuth access token into the private test `CODEX_HOME` if the test can use it without refresh. Copy only the access token and required account metadata, never the refresh token or the whole auth file. Keep the copy owner-only and out of logs, prompts, and command arguments. If no suitable token is available, sign in separately to the test account instead.
- Before copying the token, arm automatic cleanup for **20 minutes from installation**, independent of the test or chat staying open. Clean up immediately on success, failure, or cancellation; the timer is a fallback, not extra model-call time. Remove the copy, restore any previous test credentials, and stop or restart any test process that cached it. Verify cleanup without revoking the source login or touching the normal backend.
- Start with that one scenario. Stop on success. If output, errors, latency, memory or token use get worse, compare the base build. Within approved limits, vary turns, agents, session length, resume or providers to isolate the cause. Fix the problem and repeat both scenarios. Ask before further expansion. Use special builds only on request or to reproduce a problem. Set new limits for each added run.
- Do not run unrelated retries, warmups, Decisions calls, or extra subagents. Without degradation, do not use broad replays, model matrices, benchmarks, or repeated cold builds.

## Run

- Use a private temporary `CODEX_HOME` with `diagnostic_log_capture = true`. Do not use ephemeral mode. Keep sessions, databases, logs, and diagnostics in that home. Provision only the config, authentication, and resources needed. Never copy personal history or symlink shared mutable state.
- For live checks and interactive handoffs, copy `AGENTS.md` from the original `${CODEX_HOME:-$HOME/.codex}`, if present, before switching homes. Link the test home's `AGENTS.md` to that private copy. Omit it only when testing without normal instructions. When a check depends on a rule, verify that the runtime received it.
- Before live calls, set `[features.multi_agent_v2].tool_namespace = "agents"` in the isolated config. Preserve other multi-agent settings unless the check needs an override.
- Unless the behavior needs a specific checkout, use a temporary working directory. Use `--no-daemon`. For daemon or remote checks, use an isolated server, not the personal shared daemon.
- For isolated CLI launches, including interactive TUI handoffs, pass `--dangerously-bypass-approvals-and-sandbox`. This disables approvals and the SEN sandbox for that run. Use a controlled workspace. Omit the flag when testing approvals or sandboxing, or when managed policy requires those controls. Do not change build or installed defaults.
- Stop the current run at proof or failure. Inspect its evidence. If investigation or verification needs another live check, correct the issue and continue with the cheapest compatible model. Update limits and cost estimates for the additional calls. Respect later task-specific limits and managed policy.
- Missing credentials, budget, or a compatible setup block readiness. Do not report blocked or untested behavior as verified.

## Evidence and cleanup

- Record session IDs, commands, binary and source identity, expected and actual results, calls, elapsed time, and reported tokens. Report cost only when known. Otherwise mark it unknown.
- Retain private rollouts, output, and diagnostics without delaying credential cleanup. Never report or commit credentials.
- Keep failed homes until triage ends. Remove only task-owned state after retaining evidence. Titles do not make personal sessions disposable.

## Checks for affected features

- For Linux privilege grants, select file storage explicitly. For `--allow-session-state` audits, use a temporary home.
- Check enforcement on the execution host. Verify permitted and prohibited operations in a working sandbox. If unavailable, keep host protections. Continue unrelated Full Access work.
- Change collectors only if necessary. Report required collectors before removal. Verify Desktop with the candidate backend.
- For Claude Code updates, compare request effort and cache reads after increases, decreases and unchanged effort.
- Verify System1 order and acceptance with isolated real binaries and cost limits. Measure cadence gains. Exclude sensitive input from reports.
- Before expanding deferred context, compare [volume](../../../codex-rs/otel/README.md#additional-context-volume-diagnostics), success, tokens including cache and retrieval, latency, RSS and binary size.
- Check Desktop filters in a new chat. Check fork policy and `max_child_fork_percent` in a new parent.
- Verify terminal work overlap and final delivery. Count `token_usage_record` per turn offline as responses with usage, not attempts. Compare call and result times to distinguish model polls from waits inside a cell.
- Check live and replayed messages and context audits in the client. Verify worktree attachments and next-turn skills in Desktop.
