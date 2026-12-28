# Desktop SSH procedure

Use a separate SSH account to test a candidate in the actual Desktop client. The account can use the same machine. No VM or relay connection is required. An SSH alias alone does not isolate the backend.

In the examples, `dev-host` is a placeholder for the normal SSH alias. `sen-test` is a placeholder for the isolated test account and Desktop SSH alias. Replace both placeholders with the confirmed names for your host, such as a host-prefixed account (`<host>-sen-test`). Keep the normal account, installed binaries, SSH service, and daemon unchanged. This procedure separates accounts and state. It does not provide VM isolation.

**Find an existing test account first.** Before you propose account creation, list non-system accounts, home directories, and active app-server processes on the test host. Do not check only `getent passwd sen-test`.

```bash
getent passwd | awk -F: '$3 >= 1000 && $3 < 65534 {print $1, $3, $6}'
ls -la /home
ps -eo user:20,pid,etimes,comm | grep -E 'app-server|codex' || true
```

If a reusable test account exists, such as a host-prefixed `*-sen-test` account, inspect it and reuse it only as authorized.

**Plan teardown before setup.** Verify the host, test username, numeric UID (once assigned), and account ownership. Confirm exclusive use before enabling the test. Record how to identify test processes, SSH sessions, and listeners, and record the normal backend's identity and state for comparison. Agree up front whether to retain a dormant account or remove a temporary account, and obtain the corresponding authorization before enabling access. If ownership or authorized cleanup is unclear, stop before enabling access.

**Prepare the account.** Get approval before account changes or credential reuse. Create a new account only when no reusable test account exists on the host. Replace `sen-test` in the commands below with the confirmed account name. For an existing setup, skip account creation. Inspect its effective SSH access and confirm it is dormant before reuse. Back up its configuration before changes. The `install` commands below overwrite destination files. Do not rerun them blindly.

```bash
sudo useradd --create-home --user-group --shell /usr/sbin/nologin --expiredate 1970-01-02 sen-test
sudo chmod 700 /home/sen-test
sudo install -d -o sen-test -g sen-test -m 700 \
  /home/sen-test/.ssh \
  /home/sen-test/.codex \
  /home/sen-test/.local/bin \
  /home/sen-test/projects/worktree-check
```

Verify the new account cannot log in, including through public-key or certificate authorization. Keep the password locked. Do not add sudo or other privileged groups. Use the existing SSH service. Do not change its configuration.

**Arm and verify fallback cleanup.** Before enabling test SSH access or staging credentials, schedule bounded cleanup on the test host. It must run even if Desktop, the test SSH session, or the chat disappears. Use separate authorized administrative access to manage it. Confirm the scheduled deadline, the specific host and test UID, and that the job can run the host steps in the [teardown gate](#teardown-gate): withdraw SSH access, stop test processes and end sessions, and clean up staged credentials. Make it safe to run more than once for this run, without affecting a later run or the normal account. If you cannot arm and verify the fallback, do not enable access or stage credentials.

**Install the candidate.** Build and retain the verified binary pair as specified in the [build instructions](../../../../AGENTS.md#build-the-binary-first). Do not use files from a shared build cache directly. Before an update, finish teardown of any previous run and verify the test backend has stopped. Retain the previous pair and evidence for rollback. Do not overwrite binaries used by a running test.

Run this block in Bash on the test host. Enter the absolute directory of the retained pair. Both files must come from the same build.

```bash
read -r -p 'Candidate binary directory: ' candidate
case "$candidate" in /*) ;; *) echo 'Use an absolute path.'; exit 1 ;; esac
test -x "$candidate/codex" && test -x "$candidate/codex-code-mode-host" || exit 1
sudo install -m 755 "$candidate/codex" /home/sen-test/.local/bin/codex
sudo install -m 755 "$candidate/codex-code-mode-host" \
  /home/sen-test/.local/bin/codex-code-mode-host
sha256sum "$candidate/codex" "$candidate/codex-code-mode-host"
sudo sha256sum /home/sen-test/.local/bin/codex \
  /home/sen-test/.local/bin/codex-code-mode-host
```

Compare both destination hashes with the retained pair. A version string alone does not identify a candidate.

**Set the shell paths.** Put these lines before any early return in the test account's `.bashrc`. Set them in `.bash_profile` too. Keep the normal account's shell files unchanged.

```bash
export PATH="$HOME/.local/bin:/usr/local/bin:/usr/bin:/bin"
export CODEX_HOME="$HOME/.codex"
umask 077
```

**Prepare authentication and config.** Follow the [live-test OAuth rules](../../sen-live-check/SKILL.md). For approved reuse, stage only a valid OAuth access token and required account metadata under the isolated account's `CODEX_HOME`, owned by that account with mode `600`. Do not copy the whole `auth.json`, any refresh token, or personal state. If the access token is unavailable or the test backend cannot use it without refresh, sign in separately as the test account.

Back up any existing test auth privately. Before staging the token, arm host-side cleanup for **20 minutes from token installation**, even if the SSH test has a longer deadline. This is a fallback, not extra model-call time. On test handoff, tell the user when the verified backend is available to reconnect and when access expires. At the end of the test, clean up immediately using the [teardown gate](#teardown-gate).

For a new setup, create `/home/sen-test/.codex/config.toml` with these settings. For an existing setup, merge only required changes after backup:

```toml
diagnostic_log_capture = true
cli_auth_credentials_store = "file"

[features]
code_mode_host = true

[projects."/home/sen-test/projects/worktree-check"]
trust_level = "trusted"

[desktop]
git-worktree-root = "/home/sen-test/.codex/worktrees"
```

Before inference, set the authorized model, provider, and effort for the scenario. Copy required catalogs or instruction files into the test home. Update their paths. Match relevant tool settings with the target setup. Record each intentional difference.

A minimal config can expose different tools. For example, direct-message settings control whether `followup_task` is sent. If the provider rejects a tool schema, stop. Compare the effective tools and target settings. Do not disable unrelated features only to obtain a passing result. A config change does not prove that a schema defect is fixed.

When the target uses namespaced agent tools without direct messages, add its matching settings:

```toml
[features.multi_agent_v2]
enabled = true
disable_direct_message = true
tool_namespace = "agents"
```

**Prepare the fixture.** Use a small Git repository under the test account. Commit its baseline files. If skills are relevant, add `.agents/skills/cwd-sentinel/SKILL.md`. Give it a unique marker. Ignore `.agents/` in the fixture. This checks whether ignored local skills remain available after worktree creation.

**Authorize SSH access.** After staging the candidate and verifying the fallback, enable the approved test login only for this run. Record any account expiration or login-shell changes so teardown can restore the disabled state. Install only approved public-key entries. Preserve key restrictions. Do not copy private SSH keys or overwrite existing authorizations blindly. Identify the exact test-only grants to remove. If all entries in the normal account's file are approved and the test account has no existing entries to preserve, run:

```bash
sudo install -o sen-test -g sen-test -m 600 \
  "$HOME/.ssh/authorized_keys" /home/sen-test/.ssh/authorized_keys
```

**Add the Desktop alias.** Perform this step on the machine that runs Desktop, not on the test host. Resolve the existing connection with `ssh -G dev-host`. If the alias exists, inspect and reuse it. Otherwise, add a separate `Host sen-test` entry to that machine's SSH config. Use these rules:

- Keep the resolved hostname, port, identity, jump host, and required host-key settings.
- Set `User sen-test`. Do not use `HostName dev-host` unless `dev-host` is a real DNS name.
- Set `ControlMaster no` and `ControlPath none`. Do not reuse the normal connection's control socket.
- Clear inherited port forwards unless the test needs them.
- Back up the config. Preserve the existing `dev-host` entry. Inspect symlinks before editing.
- Validate the result with `ssh -G sen-test`.

Check the alias from the Desktop machine:

```bash
ssh sen-test 'printf "user=%s\nhome=%s\nconfig=%s\n" "$USER" "$HOME" "$CODEX_HOME"; command -v codex; codex --version'
```

Verify the login shell and SSH command resolve the test user, test home, and candidate path. In Desktop, open **Settings → Connections → SSH**. Enable `sen-test`. Select `/home/sen-test/projects/worktree-check`. Desktop starts the backend through this SSH connection. Do not enable relay remote control for this procedure.

**Verify the scenario.** Confirm the actual backend executable, both hashes, and `CODEX_HOME`. If Desktop installs or selects another binary, stop. Restore candidate selection before testing. An SSH shell check does not prove which binary Desktop uses.

Set the request and time limits before inference. First check a small provider turn. Then check the changed behavior. For worktree tests:

1. Record the chat cwd, workspace roots, and available fixture skill.
2. Ask the Desktop agent to create one worktree.
3. Verify the returned checkout and its attachment in Desktop.
4. On the next turn, verify that the cwd and workspace roots are unchanged.
5. Verify that the fixture skill is still listed and its marker can be read.
6. Retain the chat ID, transcript, diagnostics, binary identity, and expected and actual results.

Do not substitute TUI or API-only checks for Desktop acceptance. Keep failures and untested boundaries marked as blocked.

## Teardown gate

Start teardown immediately on success, failure (including partial setup), timeout, or cancellation. Do not wait for the fallback, triage, or PR merge. Any retry is a new bounded run.

1. Disconnect and disable or remove only the test connection in **Desktop → Settings → Connections → SSH**. Remove the run-only SSH alias from the Desktop machine's SSH config. Do not delay host cleanup if Desktop is unavailable; record what still needs client-side verification.
2. From independent administrative access on the host, withdraw the test-only SSH grants, restore any disabled account settings, and verify that the test account no longer accepts new SSH logins. A locked password or removed client alias does not block public-key login. Check the effective authorization paths; if probing, require denial by the confirmed host, not a network timeout. Do not edit the normal account or the shared SSH service.
3. Stop the isolated app-server and terminate remaining test processes and SSH sessions. Run any managed-daemon stop as the test user with the exact staged `CODEX_HOME`; the executable path alone does not select the test daemon. A managed stop is not proof of teardown. Verify no processes remain under the test UID, no SSH sessions for the test account remain (including any `sshd` children owned by root), and no test listeners or forwards remain. Use account-wide termination only after confirming the UID is exclusively assigned to this test. If scope is uncertain, stop only verified test processes and report the blocker.

   For the example account and test home:

   ```bash
   sudo -u sen-test -H env CODEX_HOME=/home/sen-test/.codex \
     /home/sen-test/.local/bin/codex app-server daemon stop
   ```

4. Remove any staged borrowed OAuth token and restore the previous test auth, if any. Verify the borrowed credentials no longer remain in test state or running processes. Never log the credentials, log out the source account, or revoke its tokens. Verify the normal backend is unchanged against the baseline without restarting it.
5. Retain private evidence, including failed homes needed for triage. Leave an explicitly authorized reusable account only if it is dormant: no SSH access, sessions, listeners, test processes, or staged credentials. Otherwise, remove the temporary account only with the agreed authorization, after reviewing ownership and preserving required evidence. Verify the account is gone after authorized removal. Keep it dormant and report removal as blocked if approval is missing. Do not delete an account or its home automatically.

Record the Desktop and host checks and account disposition before reporting readiness or integration done. Keep the fallback armed until its host cleanup is verified, then cancel any pending job before reuse. A scheduled job is not proof of teardown. Report any unavailable checks or residual access, processes, or accounts as blockers.
