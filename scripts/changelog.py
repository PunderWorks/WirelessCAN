#!/usr/bin/env python3
"""changelog.py: reads CHANGELOG.md, the source of every firmware release's notes.

Each release is a level-2 heading with its version and date, newest first:

    ## [0.1.0](https://github.com/PunderWorks/WirelessCAN/releases/tag/v0.1.0) - 2026-12-21

(the link is optional: `## 0.1.0 - 2026-12-21` works too). Everything up to the
next level-2 heading is that release's notes. Headings inside ``` code fences
don't count.

Every entry is a release: there's no `## Unreleased` section. Notes are written
in the PR that bumps `version` in src/firmware/Cargo.toml, so what's in the
changelog is what shipped (or what the bump PR is about to ship).

Commands:
    changelog.py check            CHANGELOG.md has a dated, non-empty entry for
                                  the version in src/firmware/Cargo.toml (CI runs
                                  this, so a version bump has to bring its entry)
    changelog.py tag TAG          the same, and TAG names that version (the
                                  release workflow runs this before it builds)
    changelog.py notes [VERSION]  print a release's notes (default: Cargo.toml's)
    changelog.py notes --release  the same, plus the "Installing" section the
                                  GitHub release page carries

The same pattern as Amidala's and DroidPowerSense's scripts/changelog.py, minus
Amidala's notes built into the firmware: the board has no page to show them on.
"""

import os
import re
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REPO_URL = "https://github.com/PunderWorks/WirelessCAN"
CARGO_TOML = "src/firmware/Cargo.toml"

_HEADING = re.compile(
    r"^##\s+\[?(?P<version>\d+\.\d+\.\d+)\]?(?:\([^)]*\))?"
    r"(?:\s+-\s+(?P<date>.+?))?\s*$",
    re.IGNORECASE,
)
_DATE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
_UNRELEASED = re.compile(r"unreleased", re.IGNORECASE)


def image_name(version):
    """The app image release.yml attaches: what Amidala sends for an update over CAN."""
    return "wirelesscan-%s-app.bin" % version


def release_footer(version):
    """The section a GitHub release page carries after the notes: how to install, and where
    the image comes from (release.yml attaches it after the release is published)."""
    return (
        "### Installing\n"
        "- **Over CAN:** upload `%s` on Amidala's Network page and pick the board. "
        "The board keeps its settings.\n"
        "- **First install, over USB-C:** check out the `v%s` tag and run `cargo flash` "
        "(see `src/README.md`). It writes the bootloader and partition table too, and keeps "
        "the saved settings.\n\n"
        "CI builds the image from this release's tag and attaches it below a few minutes "
        "after the release is published." % (image_name(version), version)
    )


class Entry:
    def __init__(self, version, date, body, line):
        self.version = version  # "0.1.0"
        self.date = date        # "2026-12-21", or None
        self.body = body        # the notes, stripped
        self.line = line        # 1-based line of the heading

    def __repr__(self):
        return "Entry(%r, %r, line %d)" % (self.version, self.date, self.line)


def parse(text):
    """The entries in CHANGELOG.md text, in file order. Raises ValueError on a
    level-2 heading that isn't a version heading."""
    entries = []
    fence = False
    current = None
    body = []
    for n, line in enumerate(text.replace("\r\n", "\n").split("\n"), 1):
        if line.startswith("```"):
            fence = not fence
        if not fence and line.startswith("## "):
            m = _HEADING.match(line)
            if not m and _UNRELEASED.search(line):
                raise ValueError("line %d: no 'Unreleased' section: every entry is a "
                                 "release, written in the PR that bumps the version in "
                                 "%s" % (n, CARGO_TOML))
            if not m:
                raise ValueError("line %d: %r isn't a release heading "
                                 "(want '## [X.Y.Z](link) - YYYY-MM-DD')" % (n, line))
            if current:
                entries.append(Entry(current[0], current[1], "\n".join(body).strip(), current[2]))
            current = (m.group("version"), m.group("date"), n)
            body = []
        elif current:
            body.append(line)
    if current:
        entries.append(Entry(current[0], current[1], "\n".join(body).strip(), current[2]))
    return entries


def _key(version):
    return tuple(int(p) for p in version.split("."))


def find(entries, version):
    version = version.lstrip("vV")
    for e in entries:
        if e.version == version:
            return e
    return None


def notes(text, version):
    """A release's notes, or None when CHANGELOG.md has no entry for it."""
    e = find(parse(text), version)
    return e.body if e else None


def problems(text, version):
    """What's wrong with CHANGELOG.md for releasing `version`; empty when fine."""
    try:
        entries = parse(text)
    except ValueError as err:
        return [str(err)]
    found = []
    seen = set()
    for e in entries:
        if e.version in seen:
            found.append("line %d: %s appears twice" % (e.line, e.version))
        seen.add(e.version)
        if not e.date or not _DATE.match(e.date):
            found.append("line %d: %s needs a date as YYYY-MM-DD" % (e.line, e.version))
    for a, b in zip(entries, entries[1:]):
        if _key(a.version) <= _key(b.version):
            found.append("line %d: %s comes after %s, but entries go newest first"
                         % (b.line, b.version, a.version))
    e = find(entries, version)
    if e is None:
        found.append("no entry for %s, the version in %s: add a "
                     "'## [%s](%s/releases/tag/v%s) - YYYY-MM-DD' section with its notes"
                     % (version, CARGO_TOML, version, REPO_URL, version))
    elif not e.body:
        found.append("line %d: the %s entry has no notes" % (e.line, version))
    return found


def tag_problems(tag, version):
    """What's wrong with releasing `tag` from a tree whose firmware is `version`."""
    if tag not in (version, "v" + version):
        return ["the tag %s doesn't match wcan-firmware %s: bump %s or tag v%s"
                % (tag, version, CARGO_TOML, version)]
    return []


def version_from_cargo_toml(text):
    """The [package] version from a Cargo.toml (not a dependency's)."""
    package = re.search(r"^\[package\]\s*$(.*?)(?=^\[|\Z)", text, re.M | re.S)
    match = package and re.search(r'^version\s*=\s*"([^"]+)"', package.group(1), re.M)
    if not match:
        raise ValueError("no [package] version in %s" % CARGO_TOML)
    return match.group(1)


def firmware_version(repo_root=REPO_ROOT):
    with open(os.path.join(repo_root, *CARGO_TOML.split("/")), encoding="utf-8") as f:
        return version_from_cargo_toml(f.read())


def read(repo_root=REPO_ROOT):
    with open(os.path.join(repo_root, "CHANGELOG.md"), encoding="utf-8") as f:
        return f.read()


def main(argv):
    if not argv or argv[0] not in ("check", "tag", "notes") or (argv[0] == "tag" and len(argv) != 2):
        print(__doc__.strip(), file=sys.stderr)
        return 2
    text = read()
    if argv[0] in ("check", "tag"):
        version = firmware_version()
        found = ["CHANGELOG.md: " + p for p in problems(text, version)]
        if argv[0] == "tag":
            found = ["release: " + p for p in tag_problems(argv[1], version)] + found
        for p in found:
            print(p, file=sys.stderr)
        if not found:
            print("CHANGELOG.md has an entry for %s." % version)
        return 1 if found else 0
    args = [a for a in argv[1:] if a != "--release"]
    version = (args[0] if args else firmware_version()).lstrip("vV")
    body = notes(text, version)
    if body is None:
        print("CHANGELOG.md: no entry for %s" % version, file=sys.stderr)
        return 1
    if "--release" in argv:
        body += "\n\n" + release_footer(version)
    print(body)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
