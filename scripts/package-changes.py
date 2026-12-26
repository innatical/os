#!/usr/bin/env python3
import sys
from collections import defaultdict
from pathlib import Path

IMAGES = ["amd64", "arm64", "mac"]
LIMIT = 55000


def read(path):
    if not path.is_file():
        return None
    return dict(line.split()[:2] for line in path.read_text().splitlines() if len(line.split()) >= 2)


def table(rows):
    lines = ["| Package | Before | After | Images |", "| --- | --- | --- | --- |"]
    lines += [f"| {name} | {old or ''} | {new or ''} | {', '.join(images)} |" for (name, old, new), images in sorted(rows.items())]
    return "\n".join(lines)


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: package-changes.py <dir with packages-<image>-<before|after>/packages>")
    root = Path(sys.argv[1])
    notes, changes = [], defaultdict(list)
    for image in IMAGES:
        before, after = (read(root / f"packages-{image}-{side}" / "packages") for side in ("before", "after"))
        if after is None:
            notes.append(f"- **The {image} image didn't build with these packages.** Check the run before merging.")
        elif before is None:
            notes.append(f"- The {image} image builds, but it didn't build with the old packages, so its changes aren't listed.")
        else:
            notes.append(f"- The {image} image builds.")
            for name in before.keys() | after.keys():
                if before.get(name) != after.get(name):
                    changes[(name.split(":")[0], before.get(name), after.get(name))].append(image)
    added = {k: v for k, v in changes.items() if k[1] is None}
    removed = {k: v for k, v in changes.items() if k[2] is None}
    updated = {k: v for k, v in changes.items() if k[1] and k[2]}
    parts = ["\n".join(notes)]
    for title, rows in (("New packages", added), ("Removed packages", removed)):
        if rows:
            parts.append(f"## {title}\n\n{table(rows)}")
    if updated:
        parts.append(f"## Updated packages\n\n<details><summary>{len(updated)} packages</summary>\n\n{table(updated)}\n\n</details>")
    if not changes:
        parts.append("No package changes were found.")
    text = "\n\n".join(parts)
    if len(text) > LIMIT:
        text = text[:LIMIT].rsplit("\n", 1)[0] + "\n\n</details>\n\nThe list is cut short here. The run's artifacts have all of it."
    print(text)


main()
