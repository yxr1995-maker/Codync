#!/usr/bin/env python3
"""Set the product version everywhere it lives, after checking they all agree.

    tools/bump-version.py patch | minor | X.Y.Z | X.Y.Z-fork.A.B.C
    tools/bump-version.py check

The places: apps/project.yml (Apple's MARKETING_VERSION, Android reads it too) and the Xcode project generated from it
hold the official base X.Y.Z; host/Cargo.toml and its Cargo.lock entry and apps/desktop/package.json and
package-lock.json hold the full version (pure X.Y.Z or fork X.Y.Z-fork.a.b.c). Commit them alone as
`build: bump version to X.Y.Z` (or `X.Y.Z-fork.a.b.c`). Never a major bump.
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BASE = r"(\d+\.\d+\.\d+)"
FULL = rf"({BASE}(?:-fork\.\d+\.\d+\.\d+)?)"
BASE_SPOTS = [
    ("apps/project.yml", rf"^(\s*MARKETING_VERSION: ){BASE}$", 1),
    ("apps/Codync.xcodeproj/project.pbxproj", rf"^(\s*MARKETING_VERSION = ){BASE};$", None),
]
SPOTS = [
    ("host/Cargo.toml", rf'^(version = "){FULL}"$', 1),
    ("host/Cargo.lock", rf'^(name = "codync-host"\nversion = "){FULL}"$', 1),
    ("apps/desktop/package.json", rf'^(  "version": "){FULL}",$', 1),
    ("apps/desktop/package-lock.json", rf'^(\s*"name": "codync-desktop",\n\s*"version": "){FULL}",$', 2),
]


def _found(spots: list[tuple[str, str, int | None]]) -> dict[str, list[str]]:
    versions = {}
    for path, pattern, count in spots:
        hits = re.findall(pattern, (ROOT / path).read_text(), re.M)
        if not hits or (count is not None and len(hits) != count):
            sys.exit(f"{path}: expected {count or 'some'} version line(s), found {len(hits)}")
        versions[path] = [h[1] for h in hits]
    return versions


def found() -> dict[str, list[str]]:
    return _found(SPOTS + BASE_SPOTS)


def current() -> str:
    full = {v for vs in _found(SPOTS).values() for v in vs}
    base = {v for vs in _found(BASE_SPOTS).values() for v in vs}
    now = full.pop() if len(full) == 1 else None
    if now is None or base != {now.split("-fork.")[0]}:
        versions = found()
        sys.exit("versions differ:\n" + "\n".join(f"  {p}: {', '.join(vs)}" for p, vs in versions.items()))
    return now


def next_version(now: str, arg: str) -> str:
    base_now, *fork_now = now.split("-fork.")
    major, minor, patch = map(int, base_now.split("."))
    m = re.fullmatch(rf"{BASE}-fork\.(\d+)\.(\d+)\.(\d+)", arg)
    if m:
        a, b, c = map(int, m.groups()[1:])
        if fork_now:
            x, y, z = map(int, fork_now[0].split("."))
            if base_now != m.group(1) or (a, b, c) <= (x, y, z):
                sys.exit(f"{arg} is not above {now}")
        elif (a, b, c) != (0, 0, 1):
            sys.exit("a new fork iteration on a base starts at X.Y.Z-fork.0.0.1")
        return arg
    if arg == "patch":
        if fork_now:
            x, y, z = map(int, fork_now[0].split("."))
            return f"{base_now}-fork.{x}.{y}.{z + 1}"
        return f"{major}.{minor}.{patch + 1}"
    if arg == "minor":
        if fork_now:
            sys.exit("a fork iteration advances by patch or X.Y.Z-fork.a.b.c, not minor")
        return f"{major}.{minor + 1}.0"
    if fork_now:
        sys.exit(f"use patch or X.Y.Z-fork.a.b.c to advance a fork version ({now})")
    if not re.fullmatch(BASE, arg):
        sys.exit(f"not patch, minor, X.Y.Z or X.Y.Z-fork.a.b.c: {arg}")
    new = tuple(map(int, arg.split(".")))
    if new[0] != major:
        sys.exit("never a major bump (stay on the current major)")
    if new <= (major, minor, patch):
        sys.exit(f"{arg} is not above {now}")
    return arg


def main() -> None:
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    now = current()
    if sys.argv[1] == "check":
        print(now)
        return
    new = next_version(now, sys.argv[1])
    for path, pattern, _ in SPOTS + BASE_SPOTS:
        file = ROOT / path
        value = new if path in dict.fromkeys(p for p, _, _ in SPOTS) else new.split("-fork.")[0]
        text = re.sub(pattern, lambda m: m.group(0).replace(m.group(2), value), file.read_text(), flags=re.M)
        file.write_text(text)
    if current() != new:
        sys.exit("the bump left versions behind")
    files = " ".join(p for p, _, _ in SPOTS + BASE_SPOTS)
    print(f"{now} -> {new}\ncommit: git commit -m 'build: bump version to {new}' -- {files}")


if __name__ == "__main__":
    main()
