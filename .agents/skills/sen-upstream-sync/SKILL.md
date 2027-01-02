---
name: sen-upstream-sync
description: Sync SEN with upstream Codex and collect the live backend catalog. Use for full syncs, rebases, merges, or targeted ports.
---

# Upstream Sync

Verify [remote URLs and fork history](../../../docs/porting-from-codex.md#upstream-sync) before fetching. Merge the full range for syncs, including routine rebase requests. Rebase only unpublished work unless the owner explicitly approves a history change. Use `git cherry-pick -x` for a specific port.

## Live catalog for each sync

- Use the configured backend and authorized sign-in. Follow client path `models?client_version=<client version>`, authentication, account routing, and discovery settings. Never send credentials to an unverified endpoint. This read-only request is not inference.
- Save successful raw JSON as timestamped private task-owned `models.json` outside tracked source. Validate model-list shape. Record fetch time, backend URL, client version, and returned IDs. Keep credentials/authentication headers out of evidence, logs, and commits.
- Compare with the bundled catalog. Report new models, visibility, and relevant capabilities; link saved JSON in the rebase report. Catalog presence does not prove execution. Do not automatically change model/config defaults.
- If authentication, connectivity, or discovery policy blocks a fresh fetch, report the check as blocked with its reason. Do not substitute cached data or claim live availability was checked.

## Integration and reporting

- For each sync command, enable reviewed conflict reuse without shared Git config changes. Preserve chosen strategy/history options, e.g. `--rebase-merges`. Use `git -c rerere.enabled=true -c rerere.autoupdate=false merge <upstream-target>` or `git -c rerere.enabled=true -c rerere.autoupdate=false rebase <upstream-target>`. Review reused resolutions before staging; validate affected behavior. Rerere does not prove correctness.
- After manual resolution, run `git -c rerere.enabled=true -c rerere.autoupdate=false rerere`. Continue with `git -c rerere.enabled=true -c rerere.autoupdate=false rebase --continue` or `git -c rerere.enabled=true -c rerere.autoupdate=false merge --continue`.
- For full syncs, capture baseline and target first; include the chosen upstream `main` commit and all ancestors. Report that fixed range. Focus on fork differences and affected upstream changes. Follow development validation/integration rules.
- After each rebase, group upstream changes by idea, not commit. Give one short plain sentence per idea, user effect, and source link. Keep status/validation separate.
- After full sync, update the guide's [Last incorporated commit marker](../../../docs/porting-from-codex.md#live-backend-model-catalog) in that PR. Cherry-picks do not advance it. Verify `git show -s --format='%H%n%cs%n%s' <upstream-commit>` and ancestry to the fork branch.

For upstream rebases, run builds, generators and focused compatibility checks locally. Do not run provider inference by default. Include `[skip ci]` in each new sync PR head commit. Do not use hosted CI unless requested. Do not bypass branch protection. Ask before you expand the checks.

Review upstream changes and SEN resolutions for inline text, prompts, skills, tool descriptions and review rubrics. Report text, selection, assembly and delivery changes in rebase reports and sync PRs. State if none. Link sources. Identify recipients, conditions and SEN decisions. Separate built-ins from overrides and provider additions. Source inspection does not prove delivery.

## Porting lesson: verify behavior before rejecting a fix

In [SEN #463](https://github.com/trungnt13/sen/pull/463), we reversed [upstream #68979](https://github.com/openai/codex/pull/68979). When startup skipped prewarm, the first request could still send the same reasoning effort twice: once on the request and once in a configuration update.

| Failure | What went wrong |
| --- | --- |
| **Incorrect attribution** | Existing upstream behavior was mistaken for a SEN-specific requirement. |
| **Incomplete reasoning** | Successful preconnect was treated as representative of every startup path. |
| **Circular validation** | Existing snapshots and assertions were preserved as evidence of correctness, despite encoding the bug. |
| **Acceptance failure** | The lead accepted an unsupported equivalence claim without verifying the actual request. |

Preserving fork behavior is not sufficient justification for rejecting an upstream correctness fix. Before accepting an equivalent implementation, the lead must check the upstream failure case against SEN’s observable output. For model-visible changes, inspect the outbound request. If equivalence remains uncertain, record the gap in the upstream backlog.

### Audit reversals after each sync merge

Run [audit_reversals.py](audit_reversals.py) on the merge commit before you submit the PR. Add `--result HEAD` after follow-up fixes. It needs a merge commit, so it cannot audit a rebase.

```sh
.agents/skills/sen-upstream-sync/audit_reversals.py <merge-commit>
```

It lists upstream commits whose source and assertion changes were both undone, including in hunks that Git merged automatically. Findings that an open #464 item already covers take one line. Closed items are shown again. A "possible move" note means most dropped lines also appear in another file; check that file before you dismiss the finding.

Each match is a review prompt, not proof of a defect. For each one, name the missing fix, the equivalent SEN implementation or the deliberate exclusion. Track missing fixes in #464. The tool compares lines, so it cannot see a fix that was dropped while its checks stayed, or that had no checks. Those commits appear only as hashes at the end. `--limit` caps each section and prints how many were omitted.

## Deferred upstream improvements

Update [#464](https://github.com/trungnt13/sen/issues/464) before each sync or port PR update or submission. Record missing or partial ports for supported workflows. Avoid duplicate entries. Include source, impact, blocker and completion check. Cite the issue in the PR. Report failed updates as blockers.

Exclude intentional differences and equivalent implementations. Assess performance under [Full Access](../../../docs/porting-from-codex.md#full-access-and-restricted-execution). Keep restricted execution fixes for security, correctness and compatibility. Require a supported use case for sandbox expansion or optimization. After each relevant merge, check `main` and remove obsolete or resolved entries. Ancestry alone is insufficient.
