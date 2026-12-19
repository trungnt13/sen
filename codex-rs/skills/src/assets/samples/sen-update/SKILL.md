---
name: sen-update
description: Update SEN itself, its execution host, or a named SEN app server. Use for a bare "update" when no other task is in scope.
---

For "update" with no other target, update the SEN package running commands on this host. Run `"$SEN_PACKAGE_BIN" update` and then `"$SEN_PACKAGE_BIN" --version`. This path follows the selected release even if PATH or CODEX_HOME points elsewhere. If unset or ambiguous, ask which installation to update. A PATH match does not establish ownership. These commands do not update a daemon’s private copy.

For a specific target, run the matching command on that host under the installation owner’s account. Use existing authorized shell or SSH access; an app-server connection alone is not shell access.

- Full CLI, including its embedded app server: `sen update`.
- Standalone app server: `sen-app-server update`.
- Standalone executor: `sen-exec-server update`.

Bundled executors update with their parent package. Do not update unrelated installations, publish a release, or restart services without a separate request. Report host, package, installed version and any restart still needed. If the update fails, report the error; don't switch installers or bypass verification.
