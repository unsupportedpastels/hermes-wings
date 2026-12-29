"""Offline tests for the part 1 notice comparison and refresh."""

import unittest

if __package__:
    from . import rust_notices as notices
else:
    import rust_notices as notices


class LinkedNotices(unittest.TestCase):
    text = (
        "Intro\n1. Rust crates linked into the program (1)\n\n"
        "sample 1.0.0\n  License: MIT [T1] (only on Linux)\n  Source: https://example.test\n"
        "  Copyright 2017 Sample Authors\nRust standard library 1.100.1\nRest\n[T1] MIT\n"
    )

    def test_detects_replacement_without_count_change(self):
        problems = list(notices.checks(self.text, {"sample 2.0.0": {"Linux"}}))
        self.assertEqual(
            problems, ["missing: sample 2.0.0", "not linked: sample 1.0.0"]
        )

    def test_count_and_platform_are_checked(self):
        problems = list(
            notices.checks(
                self.text.replace("(1)", "(2)"), {"sample 1.0.0": {"Windows"}}
            )
        )
        self.assertEqual(len(problems), 2)
        self.assertIn("heading", problems[0])
        self.assertIn("wrong platforms", problems[1])

    def test_refresh_keeps_credits_notes_and_following_sections(self):
        packages = {"sample 1.0.0": {}}
        platforms = {"sample 1.0.0": set(notices.SYSTEMS)}
        text = self.text.replace("(only", "(note; only")
        fixed = notices.refresh(text, packages, platforms)
        self.assertIn("MIT [T1] (note)\n", fixed)
        self.assertIn("Copyright 2017 Sample Authors", fixed)
        self.assertTrue(
            fixed.endswith("Rust standard library 1.100.1\nRest\n[T1] MIT\n")
        )
        self.assertEqual(notices.refresh(fixed, packages, platforms), fixed)
        self.assertFalse(list(notices.checks(fixed, platforms)))
