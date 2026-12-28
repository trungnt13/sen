---
name: sen-release
description: Prepare, publish, verify, or recover SEN CLI releases. Use for release notes, release workflows, Linux v3 and PGO builds, packaging, and the release installer.
---

# SEN Release

- Read the [release procedure](references/procedure.md) for publication, recovery, verification, or release notes.
- Read the [release contract](references/contract.md) for versions, packages, checksums, publication, or installer changes.
- Read the [Linux release guide](references/linux.md) for independent v3 builds, release PGO, or training.
- Read the [V8 dependency contract](references/contract.md#v8-dependency-release) to verify, build, or publish the required V8 pair.

Get separate approval for publication, installation and restarts. Use authorized access for remote updates.

## Release gates

- Build the four [programs](../../../docs/porting-from-codex.md#release-and-installation) from one pinned candidate per target. Publish and verify the matching V8 archives and bindings before changing pins.
- Reuse the pinned profile. For [retraining](references/linux.md#train-the-pgo-profile), require at least 0.5% lower median paired CPU time on the same commit with equivalent work and identical settings. Verify repeatability above noise and no material regression.
- Run native smoke checks before publishing each target marker. Verify standard Linux on Ubuntu 22.04 and Alpine. Publish each verified target immediately, including v3, in [contract order](references/contract.md#reuse-and-publish).
- If Apple Silicon would delay a release or cannot be built, get candidate-specific approval for Linux-only publication. Verify both Linux targets. Do not mark Latest or sync main. Release completion requires v3 unless the owner approves a skip.
