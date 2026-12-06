"""Regression checks for the permission comparator's command-line interface."""

import json
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


COMPARATOR = Path(__file__).with_name("compare-permissions.py")
REMOVED = "entity_role::test_01_explicit_allow"
SUBSTITUTED = "entity_role::test_01_substituted"


class ScenarioNamesTest(unittest.TestCase):
    def test_requires_canonical_names_in_each_report(self):
        names = runpy.run_path(str(COMPARATOR))["CANONICAL_NAMES"]
        observation = {
            "func_view": True,
            "query_view": True,
            "expected_visible": True,
            "joint_statuses": [
                [role, 3, True] for role in ("Admin", "Editor", "Public", "Role A", "Viewer")
            ],
        }
        canonical = dict.fromkeys(names, observation)
        invalid = canonical.copy()
        invalid[SUBSTITUTED] = invalid.pop(REMOVED)

        with tempfile.TemporaryDirectory() as directory:
            php = Path(directory) / "php.json"
            rust = Path(directory) / "rust.json"

            def compare(left, right):
                php.write_text(json.dumps(left), encoding="utf-8")
                rust.write_text(json.dumps(right), encoding="utf-8")
                return subprocess.run(
                    [sys.executable, str(COMPARATOR), str(php), str(rust)],
                    capture_output=True,
                    text=True,
                    check=False,
                )

            result = compare(canonical, canonical)
            self.assertEqual(result.returncode, 0, result.stderr)
            missing = canonical.copy()
            del missing[REMOVED]
            for label, left, right in (
                ("both substitute", invalid, invalid),
                ("PHP substitutes", invalid, canonical),
                ("Rust substitutes", canonical, invalid),
                ("PHP missing", missing, canonical),
                ("Rust missing", canonical, missing),
            ):
                with self.subTest(label=label):
                    result = compare(left, right)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(REMOVED, result.stderr)
                    if "substitute" in label:
                        self.assertIn(SUBSTITUTED, result.stderr)


if __name__ == "__main__":
    unittest.main()
