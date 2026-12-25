#!/usr/bin/env python3
"""Runs innos end to end: python3 e2e/run.py [suite[:layout] ...], or --list to see them all.

changed            instead of suites: what changed or failed since it last passed on GitHub
changed=<ref>      what changed since a commit
--quick            one layout for each suite
--only=<text>      only scenarios with this in their title, or one of several: "a disk|a zone"
INNOS_E2E_KEEP=1   leave the servers up afterwards
INNOS_E2E_IMAGE    the server image (docker/drill.sh build makes innos-drill)
INNOS_E2E_LOGS     where logs go: of failed scenarios always (default target/e2e-logs), and of the rest when it's set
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

from bed import LOGS, Bed, say
from changed import affected
from layouts import LAYOUTS

SUITES = sorted(p.stem for p in (Path(__file__).parent / "suites").glob("[a-z]*.py"))


# The slowest first, so a long suite doesn't start last on GitHub.
SLOWEST = ("backups", "databases", "deploys", "updates", "recovery", "engines", "growth", "loss")
QUICK = {"basics": ("standalone", "single", "pair", "three")}


def plan(quick=False):
    every = [f"{suite}:{layout}" for suite in SUITES for layout in importlib.import_module(f"suites.{suite}").LAYOUTS]
    if not quick:
        return every
    kept = lambda suite, layout: layout in QUICK.get(suite, ("pair",)) or "pair" not in importlib.import_module(f"suites.{suite}").LAYOUTS
    return [name for name in every if kept(*name.split(":"))]


def choose(wanted, quick=False):
    every = plan(quick)
    chosen = set()
    for want in wanted or ["all"]:
        if want == "all":
            found = every
        elif want.split("=")[0] == "changed":
            found = affected(every, plan(quick=True), want.partition("=")[2])
        else:
            found = [p for p in every if want in (p, p.split(":")[0])]
            if not found:
                sys.exit(f"nothing matches {want}; pick from {every}")
        chosen.update(found)
    return [p for p in every if p in chosen]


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
        return [("the servers start and form the layout", str(error), time.monotonic() - began)], {}
    for title, when, body in module.scenarios:
        if not when(layout) or (only and not any(part in title for part in only.split("|"))):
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
    if "INNOS_E2E_LOGS" in os.environ:
        bed.collect("end")
    bed.close()
    return results, bed.measured


def main():
    args = sys.argv[1:]
    chosen = choose([a for a in args if not a.startswith("--")], "--quick" in args)
    if "--list" in args:
        suite = lambda name: name.split(":")[0]
        size = lambda name: len(LAYOUTS[name.split(":")[1]].servers)
        slow = lambda name: SLOWEST.index(suite(name)) if suite(name) in SLOWEST else len(SLOWEST)
        print(json.dumps(sorted(chosen, key=lambda name: (slow(name), -size(name)))))
        return
    only = next((a.removeprefix("--only=") for a in args if a.startswith("--only=")), None)
    failed = []
    summary = []
    numbers = []
    for name in chosen:
        results, measured = run(*name.split(":"), only)
        LOGS.mkdir(parents=True, exist_ok=True)
        (LOGS / f"{name.replace(':', '-')}.json").write_text(json.dumps({
            "suite": name,
            "scenarios": [{"title": title, "failure": failure, "seconds": round(took, 1)} for title, failure, took in results],
            "measured": measured,
        }, indent=1))
        numbers += [f"| {name} | {what} | {value} |" for what, value in measured.items()]
        for title, failure, took in results:
            summary.append(f"| {'❌' if failure else '✅'} | {name} | {title} | {took:.0f}s |")
            if failure:
                failed.append(f"{name}: {title}: {failure}")
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a") as out:
            out.write("| | Suite | Scenario | Took |\n|---|---|---|---|\n" + "\n".join(summary) + "\n")
            if numbers:
                out.write("\n| Suite | Measured | |\n|---|---|---|\n" + "\n".join(numbers) + "\n")
    print(f"\n{len(summary) - len(failed)} passed, {len(failed)} failed")
    for line in failed:
        print(f"  FAIL {line[:700]}")
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
