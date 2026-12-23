"""Self-check for bump-version.py: python3 tools/bump-version-test.py"""

import importlib.util
import pathlib
import sys

sys.dont_write_bytecode = True

spec = importlib.util.spec_from_file_location("bump_version", pathlib.Path(__file__).with_name("bump-version.py"))
bump = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bump)


def refused(now, arg):
    try:
        bump.next_version(now, arg)
    except SystemExit:
        return True
    return False


assert bump.next_version("2.43.0", "patch") == "2.43.1"
assert bump.next_version("2.43.9", "minor") == "2.44.0"
assert bump.next_version("2.43.0", "2.43.2") == "2.43.2"
# Versions compare as numbers, not text.
assert bump.next_version("2.9.0", "2.10.0") == "2.10.0"
assert refused("2.43.0", "3.0.0"), "never a major bump"
assert refused("2.43.0", "2.43.0"), "not above the current version"
assert refused("2.43.0", "2.42.9")
assert refused("2.43.0", "major")
# Fork SemVer iterations: official base vs full X.Y.Z-fork.a.b.c version.
assert bump.next_version("2.64.3", "2.64.3-fork.0.0.1") == "2.64.3-fork.0.0.1"
assert bump.next_version("2.64.4", "2.64.3-fork.0.0.1") == "2.64.3-fork.0.0.1"
assert bump.next_version("2.64.3-fork.0.0.1", "patch") == "2.64.3-fork.0.0.2"
assert bump.next_version("2.64.3-fork.0.0.1", "2.64.3-fork.0.1.0") == "2.64.3-fork.0.1.0"
assert refused("2.64.3-fork.0.0.1", "2.64.3-fork.0.0.1"), "same fork iteration is not above"
assert refused("2.64.3-fork.0.0.1", "2.64.3-fork.0.0.0")
assert refused("2.64.3-fork.0.0.1", "2.64.4-fork.0.0.2"), "changing the base needs 0.0.1"
assert refused("2.64.3", "2.64.4-fork.0.1.0")
assert refused("2.64.3-fork.0.0.1", "2.64.3")
assert refused("2.64.3-fork.0.0.1", "3.0.0-fork.0.0.1")
# Every place the version lives still matches its pattern, and they agree.
now = bump.current()
full = {v for vs in bump._found(bump.SPOTS).values() for v in vs}
base = {v for vs in bump._found(bump.BASE_SPOTS).values() for v in vs}
assert full == {now} and base == {now.split("-fork.")[0]}
if "-fork." in now:
    import re
    assert re.fullmatch(r"\d+\.\d+\.\d+-fork\.\d+\.\d+\.\d+", now)
assert bump.current()
print("ok")
