#!/usr/bin/env python3
"""Tests for changelog.py: python3 -m unittest discover -s scripts -p 'test_changelog.py'"""

import io
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import changelog  # noqa: E402

GOOD = """# Changelog

Intro text.

## [2.0.0](https://github.com/PunderWorks/WirelessCAN/releases/tag/v2.0.0) - 2026-12-19

### Added
- Sequences.

```
## not a heading, it's in a code block
```

## 1.4.1 - 2026-09-19

### Fixed
- A thing.
"""


class ParseTest(unittest.TestCase):
    def test_reads_entries_in_order(self):
        entries = changelog.parse(GOOD)
        self.assertEqual([e.version for e in entries], ["2.0.0", "1.4.1"])
        self.assertEqual(entries[0].date, "2026-12-19")
        self.assertEqual(entries[1].date, "2026-09-19")

    def test_heading_in_code_fence_stays_in_the_body(self):
        body = changelog.notes(GOOD, "2.0.0")
        self.assertIn("## not a heading", body)
        self.assertTrue(body.startswith("### Added"))
        self.assertTrue(body.endswith("```"))

    def test_notes_accepts_a_tag(self):
        self.assertEqual(changelog.notes(GOOD, "v1.4.1"), "### Fixed\n- A thing.")

    def test_notes_for_a_missing_version_is_none(self):
        self.assertIsNone(changelog.notes(GOOD, "9.9.9"))

    def test_crlf(self):
        self.assertEqual(changelog.notes(GOOD.replace("\n", "\r\n"), "1.4.1"),
                         "### Fixed\n- A thing.")

    def test_a_stray_level_two_heading_is_an_error(self):
        with self.assertRaises(ValueError):
            changelog.parse("## [1.0.0] - 2026-01-01\n\nx\n\n## Notes\n")


class ProblemsTest(unittest.TestCase):
    def test_good_changelog_passes(self):
        self.assertEqual(changelog.problems(GOOD, "2.0.0"), [])

    def test_missing_entry_for_the_version(self):
        found = changelog.problems(GOOD, "2.0.1")
        self.assertEqual(len(found), 1)
        self.assertIn("no entry for 2.0.1", found[0])

    def test_entry_needs_a_date(self):
        text = "## [1.1.0](link)\n\n- x\n\n## 1.0.0 - 2026-01-01\n\n- y\n"
        found = changelog.problems(text, "1.1.0")
        self.assertEqual(len(found), 1)
        self.assertIn("needs a date", found[0])

    def test_bad_date(self):
        text = "## 1.1.0 - December 19\n\n- x\n"
        self.assertIn("needs a date", changelog.problems(text, "1.1.0")[0])

    def test_empty_entry(self):
        text = "## 1.1.0 - 2026-12-19\n\n## 1.0.0 - 2026-01-01\n\n- y\n"
        self.assertIn("has no notes", changelog.problems(text, "1.1.0")[0])

    def test_entries_newest_first(self):
        text = "## 1.0.0 - 2026-01-01\n\n- y\n\n## 1.1.0 - 2026-12-19\n\n- x\n"
        self.assertIn("newest first", changelog.problems(text, "1.1.0")[0])

    def test_duplicate_version(self):
        text = "## 1.1.0 - 2026-12-19\n\n- x\n\n## 1.1.0 - 2026-12-18\n\n- y\n"
        found = changelog.problems(text, "1.1.0")
        self.assertTrue(any("appears twice" in p for p in found))

    def test_unreleased_section_is_refused(self):
        for heading in ("## Unreleased", "## [Unreleased]", "## unreleased - 2026-12-19"):
            text = heading + "\n\n- x\n\n## 1.1.0 - 2026-12-19\n\n- y\n"
            found = changelog.problems(text, "1.1.0")
            self.assertEqual(len(found), 1, heading)
            self.assertIn("no 'Unreleased' section", found[0])

    def test_empty_unreleased_is_refused_too(self):
        found = changelog.problems("## Unreleased\n\n## 1.1.0 - 2026-12-19\n\n- x\n", "1.1.0")
        self.assertIn("no 'Unreleased' section", found[0])

    def test_unreleased_inside_a_code_fence_is_just_text(self):
        text = "## 1.1.0 - 2026-12-19\n\n```\n## Unreleased\n```\n"
        self.assertEqual(changelog.problems(text, "1.1.0"), [])

    def test_malformed_heading_is_reported_not_raised(self):
        found = changelog.problems("## Notes\n", "1.0.0")
        self.assertEqual(len(found), 1)
        self.assertIn("isn't a release heading", found[0])


class RepoChangelogTest(unittest.TestCase):
    """The real CHANGELOG.md passes the check CI runs."""

    def test_repo_changelog_has_an_entry_for_the_firmware_version(self):
        version = changelog.firmware_version()
        self.assertEqual(changelog.problems(changelog.read(), version), [])


class MainTest(unittest.TestCase):
    def run_main(self, argv):
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = changelog.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_release_flag_appends_the_installing_section(self):
        code, out, _ = self.run_main(["notes", "--release"])
        self.assertEqual(code, 0)
        version = changelog.firmware_version()
        self.assertTrue(out.rstrip().endswith(changelog.release_footer(version)))

    def test_release_footer_names_that_versions_image(self):
        footer = changelog.release_footer("1.2.3")
        self.assertTrue(footer.startswith("### Installing"))
        self.assertIn("`wirelesscan-1.2.3-app.bin`", footer)
        self.assertIn("`v1.2.3`", footer)

    def test_notes_takes_a_tag_on_the_command_line(self):
        code, out, _ = self.run_main(["notes", "v0.1.0", "--release"])
        self.assertEqual(code, 0)
        self.assertIn("`wirelesscan-0.1.0-app.bin`", out)

    def test_notes_for_a_missing_version_fails(self):
        self.assertEqual(self.run_main(["notes", "9.9.9"])[0], 1)

    def test_check_passes_on_the_repo(self):
        code, out, _ = self.run_main(["check"])
        self.assertEqual(code, 0)
        self.assertIn(changelog.firmware_version(), out)

    def test_tag_of_the_firmware_version_passes(self):
        version = changelog.firmware_version()
        self.assertEqual(self.run_main(["tag", "v" + version])[0], 0)

    def test_tag_of_another_version_fails(self):
        code, _, err = self.run_main(["tag", "v9.9.9"])
        self.assertEqual(code, 1)
        self.assertIn("doesn't match", err)

    def test_tag_needs_a_tag(self):
        self.assertEqual(self.run_main(["tag"])[0], 2)

    def test_unknown_command(self):
        self.assertEqual(self.run_main(["frobnicate"])[0], 2)
        self.assertEqual(self.run_main([])[0], 2)


class TagProblemsTest(unittest.TestCase):
    def test_accepts_with_or_without_v(self):
        self.assertEqual(changelog.tag_problems("v0.1.0", "0.1.0"), [])
        self.assertEqual(changelog.tag_problems("0.1.0", "0.1.0"), [])

    def test_rejects_a_mismatch(self):
        found = changelog.tag_problems("v0.2.0", "0.1.0")
        self.assertEqual(len(found), 1)
        self.assertIn("doesn't match wcan-firmware 0.1.0", found[0])


class FirmwareVersionTest(unittest.TestCase):
    def test_reads_src_firmware_cargo_toml(self):
        with tempfile.TemporaryDirectory() as root:
            os.makedirs(os.path.join(root, "src", "firmware"))
            with open(os.path.join(root, "src", "firmware", "Cargo.toml"), "w") as f:
                f.write('[package]\nname = "wcan-firmware"\nversion = "1.2.3"\n\n'
                        '[dependencies]\nfoo = { version = "9.9.9" }\n')
            self.assertEqual(changelog.firmware_version(root), "1.2.3")

    def test_ignores_dependency_versions(self):
        text = '[package]\nname = "x"\n\n[dependencies.log]\nversion = "0.4"\n'
        with self.assertRaises(ValueError):
            changelog.version_from_cargo_toml(text)

    def test_reads_the_real_file(self):
        self.assertRegex(changelog.firmware_version(), r"^\d+\.\d+\.\d+$")


if __name__ == "__main__":
    unittest.main()
