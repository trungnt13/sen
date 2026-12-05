---
name: sen-desktop-ssh-test
description: Stage, verify, and tear down an isolated SEN app-server in Codex Desktop over SSH.
---

# SEN Desktop SSH tests

Test a candidate through Desktop without replacing the normal backend.
Use a separate Unix account, private state, and a separate SSH alias.
An alias with the normal user does not isolate the backend.

Read [the procedure](references/setup.md) before setup, updates, experiments, or teardown.
Follow `sen-build` and `sen-live-check` for build and live-test requirements.
Keep commands and config consistent with the candidate version.

- Confirm the host, account, candidate pair, and expected result.
- Check the host for an existing test account before you propose account creation.
- Inspect an existing setup before you change it. Check for another active owner.
- Reuse valid configuration. Back it up before changes. Do not rerun overwrite commands blindly.
- Obtain authorization before account changes or credential reuse. Arm host-side fallback cleanup before granting test SSH access or staging credentials. Borrowed OAuth still has a 20-minute fallback from installation.
- Change only the test setup. Keep the normal account and backend unchanged.
- Configure the SSH alias on the Desktop machine, not the remote host.
- Verify the actual Desktop backend identity. Shell startup alone is not acceptance.
- Set call and time limits before inference. Stop the current run at proof or failure. Follow `sen-live-check` to investigate and retry.
- On success, failure, timeout, or cancellation, immediately complete and verify [teardown](references/setup.md#teardown-gate). Do not defer it to merge or report readiness or integration done while teardown is unverified. Retain private evidence and report any blockers.

Use the worktree scenario only for worktree changes. For other experiments,
select a small Desktop scenario that checks the requested behavior.
Skill use does not authorize deployment, account removal, or unrelated cleanup.
