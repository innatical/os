#!/usr/bin/env python3
import json
import subprocess
import sys


def compare(a, op, b):
    return subprocess.run(["dpkg", "--compare-versions", a, op, b]).returncode == 0


def matches(entry, name, version):
    if entry.get("managers") and "apt" not in entry["managers"]:
        return False
    if name not in entry["names"]:
        return False
    if any(compare(version, "eq", v) for v in entry.get("versions", [])):
        return True
    start, before = entry.get("from"), entry.get("before")
    if start is None and before is None:
        return False
    return (start is None or compare(version, "ge", start)) and (before is None or compare(version, "lt", before))


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: blocked.py <packages.json> < <lines of package and version>")
    with open(sys.argv[1]) as file:
        entries = json.load(file)["entries"]
    installed = [(words[0].split(":")[0], words[1]) for words in map(str.split, sys.stdin) if len(words) == 2]
    if not installed:
        sys.exit("there are no packages to check")
    found = [(name, version, e) for name, version in installed for e in entries if matches(e, name, version)]
    for name, version, entry in found:
        print(f"{name} {version} is blocked ({entry['id']}): {entry['about']}", file=sys.stderr)
    if found:
        sys.exit(1)
    print(f"none of the {len(installed)} packages are blocked")


main()
