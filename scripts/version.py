#!/usr/bin/env python3
"""The one version that the core and the door share.

  scripts/version.py              print it; fail unless every place that states it agrees
  scripts/version.py set 0.7.0    write it to all of them
  scripts/version.py check BASE   also fail when what gets deployed differs from the git
                                  commit BASE and the version is not higher than there
"""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NUMBER = r"(\d+\.\d+\.\d+)"
# (file, pattern whose only group is the version); each must match exactly once.
PLACES = [
    ("crates/logic/Cargo.toml", rf'(?m)^version = "{NUMBER}"$'),
    ("crates/worker/Cargo.toml", rf'(?m)^version = "{NUMBER}"$'),
    ("Cargo.lock", rf'(?m)^name = "mailroom-logic"\nversion = "{NUMBER}"$'),
    ("Cargo.lock", rf'(?m)^name = "mailroom-worker"\nversion = "{NUMBER}"$'),
    ("door/package.json", rf'(?m)^  "version": "{NUMBER}",$'),
    ("door/package-lock.json", rf'(?m)^  "version": "{NUMBER}",$'),
    ("door/package-lock.json", rf'(?m)^      "name": "mailroom",\n      "version": "{NUMBER}",$'),
    ("door/src/auth.ts", rf'(?m)^export const VERSION = "{NUMBER}";$'),
]
# What ends up in a deployed Worker.
DEPLOYED = [
    "Cargo.toml",
    "Cargo.lock",
    "crates/logic/Cargo.toml",
    "crates/logic/src",
    "crates/worker/Cargo.toml",
    "crates/worker/build.rs",
    "crates/worker/src",
    "door/package.json",
    "door/package-lock.json",
    "door/src",
]


def fail(message):
    sys.exit(f"version: {message}")


def git(*args):
    done = subprocess.run(["git", "-C", str(ROOT), *args], capture_output=True, text=True)
    if done.returncode != 0:
        fail(f"git {' '.join(args)}: {done.stderr.strip()}")
    return done.stdout


def find(file, pattern, text):
    found = list(re.finditer(pattern, text))
    if len(found) != 1:
        fail(f"{file}: expected one version, found {len(found)}")
    return found[0]


def current():
    stated = [(file, find(file, p, (ROOT / file).read_text()).group(1)) for file, p in PLACES]
    if len({version for _, version in stated}) != 1:
        fail("the places disagree:\n" + "\n".join(f"  {v}  {file}" for file, v in stated))
    return stated[0][1]


def write(version):
    if not re.fullmatch(NUMBER, version):
        fail(f"{version!r} is not MAJOR.MINOR.PATCH")
    for file, pattern in PLACES:
        text = (ROOT / file).read_text()
        start, end = find(file, pattern, text).span(1)
        (ROOT / file).write_text(text[:start] + version + text[end:])


def check(base):
    now = current()
    changed = git("diff", "--name-only", base, "--", *DEPLOYED).split()
    if not changed:
        return
    file, pattern = PLACES[0]
    before = find(f"{base}:{file}", pattern, git("show", f"{base}:{file}")).group(1)
    if tuple(map(int, now.split("."))) <= tuple(map(int, before.split("."))):
        fail(
            f"still {now} (the base has {before}), but this changes what gets deployed:\n"
            + "\n".join(f"  {f}" for f in changed)
            + "\nRaise it with: scripts/version.py set X.Y.Z"
        )


def main(args):
    match args:
        case []:
            pass
        case ["set", version]:
            write(version)
        case ["check", base]:
            check(base)
        case _:
            sys.exit(__doc__)
    print(current())


main(sys.argv[1:])
