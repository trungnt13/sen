#!/usr/bin/env python3

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from codex_package.cargo import source_binaries_for_target
from codex_package.targets import PACKAGE_VARIANTS


class SourceBinariesForTargetTest(unittest.TestCase):
    def test_package_with_prebuilt_binaries_builds_nothing(self) -> None:
        self.assertEqual(
            source_binaries_for_target(
                PACKAGE_VARIANTS["codex"],
                build_entrypoint=False,
                build_code_mode_host=False,
                build_exec_server=False,
            ),
            [],
        )

    def test_windows_package_with_prebuilt_entrypoint_and_helpers_builds_nothing(
        self,
    ) -> None:
        self.assertEqual(
            source_binaries_for_target(
                PACKAGE_VARIANTS["codex"],
                build_entrypoint=False,
                build_code_mode_host=False,
                build_exec_server=False,
            ),
            [],
        )

    def test_missing_code_mode_host_is_built_for_app_server(self) -> None:
        self.assertEqual(
            source_binaries_for_target(
                PACKAGE_VARIANTS["codex-app-server"],
                build_entrypoint=False,
                build_code_mode_host=True,
                build_exec_server=True,
            ),
            ["codex-code-mode-host", "codex-exec-server"],
        )

if __name__ == "__main__":
    unittest.main()
