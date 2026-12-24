#!/usr/bin/env python3
"""Runs innos end to end: python3 e2e/run.py [suite[:layout] ...], or --list to see them all.

--list --quick     what a pull request runs: one layout for each suite
--only=<text>      only scenarios with this in their title
INNOS_E2E_KEEP=1   leave the servers up afterwards
INNOS_E2E_IMAGE    the server image (docker/drill.sh build makes innos-drill)
INNOS_E2E_LOGS     where logs of failed scenarios go (default target/e2e-logs)
"""

import importlib
import json
import os
import sys
import time
import traceback
from pathlib import Path

sys.dont_write_bytecode = True
os.chdir(Path(__file__).parent.parent)

from bed import Bed, say
from layouts import LAYOUTS

SUITES = sorted(p.stem for p in (Path(__file__).parent / "suites").glob("[a-z]*.py"))


QUICK = {"basics": ("standalone", "single", "pair", "three")}


def plan(quick=False):
    every = [f"{suite}:{layout}" for suite in SUITES for layout in importlib.import_module(f"suites.{suite}").LAYOUTS]
    if not quick:
        return every
    kept = lambda suite, layout: layout in QUICK.get(suite, ("pair",)) or "pair" not in importlib.import_module(f"suites.{suite}").LAYOUTS
    return [name for name in every if kept(*name.split(":"))]


def run(suite, layout, only):
    module = importlib.import_module(f"suites.{suite}")
    layout = LAYOUTS[layout]
    results = []
    began = time.monotonic()
    options = module.bed(layout) if hasattr(module, "bed") else {}
    say(f"== {suite} on {layout.name}")
    bed = None
    try:
        bed = Bed(f"{suite}-{layout.name}", servers=layout.servers, cluster=layout.cluster, **options)
        bed.layout = layout
        results.append(("the servers start and form the layout", None, time.monotonic() - began))
        say(f"  ok    up in {time.monotonic() - began:.0f}s")
    except Exception as error:
        traceback.print_exc()
        return [("the servers start and form the layout", str(error), time.monotonic() - began)]
    for title, when, body in module.scenarios:
        if not when(layout) or (only and only not in title):
            continue
        began = time.monotonic()
        failure = None
        try:
            body(bed)
        except Exception as error:
            failure = str(error) or repr(error)
            traceback.print_exc()
            try:
                bed.collect(f"{len(results)}")
                bed.mend()
            except Exception:
                traceback.print_exc()
        took = time.monotonic() - began
        say(f"  {'FAIL' if failure else 'ok  '}  {title} ({took:.0f}s)")
        results.append((title, failure, took))
        if failure and getattr(module, "STOP", False):
            break
    bed.close()
    return results


def main():
    args = sys.argv[1:]
    if "--list" in args:
        names = [a for a in args if not a.startswith("--")]
        print(json.dumps([p for p in plan("--quick" in args and not names) if not names or p in names or p.split(":")[0] in names]))
        return
    only = next((a.removeprefix("--only=") for a in args if a.startswith("--only=")), None)
    wanted = [a for a in args if not a.startswith("--")]
    everything = plan()
    chosen = [p for p in everything if not wanted or any(p == w or p.split(":")[0] == w for w in wanted)]
    if not chosen:
        sys.exit(f"nothing matches {wanted}; pick from {everything}")
    failed = []
    summary = []
    for name in chosen:
        for title, failure, took in run(*name.split(":"), only):
            summary.append(f"| {'❌' if failure else '✅'} | {name} | {title} | {took:.0f}s |")
            if failure:
                failed.append(f"{name}: {title}: {failure}")
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a") as out:
            out.write("| | Suite | Scenario | Took |\n|---|---|---|---|\n" + "\n".join(summary) + "\n")
    print(f"\n{len(summary) - len(failed)} passed, {len(failed)} failed")
    for line in failed:
        print(f"  FAIL {line[:700]}")
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
