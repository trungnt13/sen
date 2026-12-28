---
name: sen-release
description: Prepare, publish, verify, or recover SEN CLI releases. Use for release notes, release workflows, Linux v3 and PGO builds, packaging, and the release installer.
---

# SEN Release

Get separate approval for publication, installation and restarts. Use authorized access for remote updates.

Follow the [release procedure](references/procedure.md) for dispatch, recovery, verification and release notes. Use the [version rules](references/contract.md#version) before selecting a candidate.

## Release gates

- Build the four [programs](../../../docs/porting-from-codex.md#release-and-installation) from one pinned candidate. Publish and verify the [V8 archives and bindings](references/contract.md#v8-dependency-release) before changing pins.
- Follow the [build and smoke checks](references/contract.md#build-and-package), [Linux v3 build](references/linux.md#linux-v3-package) and [installer contract](references/contract.md#installer). Reuse the pinned profile unless a replacement passes the [PGO acceptance checks](references/linux.md#train-the-pgo-profile).
- Apply the [publication and completion gates](references/contract.md#reuse-and-publish) unless the owner approves Linux-only publication.

## Linux-only publication

If Apple Silicon would delay a release or cannot be built, obtain approval for that candidate. Set `linux_only=true` on dispatch and resume. Follow the normal [per-target checks and publication order](references/contract.md#reuse-and-publish) for both Linux targets. Skip macOS, Latest promotion and main sync.

Publication does not complete the release. Before selecting the next version, finish the outstanding release or obtain and record a separate owner exception for the exact tag and commit. That exception permits version selection only.
