#!/usr/bin/env python3
"""Runs innos end to end: python3 e2e/run.py [suite[:layout] ...], or --list to see them all.

changed            instead of suites: what changed or failed since it last passed on GitHub
changed=<ref>      what changed since a commit
--areas            like --list, but by area
--older            only print the version that the upgrade suite starts from
--quick            one layout for each suite
--on=digitalocean  on real servers that it makes and deletes, which costs money. See e2e/real.py
--only=<text>      only scenarios with this in their title, or one of several: "a disk|a zone"
INNOS_E2E_KEEP=1   leave the servers up afterwards
INNOS_E2E_IMAGE    the server image (docker/drill.sh build makes innos-drill)
INNOS_E2E_OLDER    the server image that the upgrade suite starts from (default innos-older)
INNOS_E2E_BUCKET   a real bucket for the recovery and whole suites, as the JSON of a config's backups without its key.
                   It needs a prefix, and what's in that folder stays there afterwards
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

import bed as beds
from bed import LOGS, say
from changed import affected, older
from layouts import LAYOUTS

SUITES = sorted(p.stem for p in (Path(__file__).parent / "suites").glob("[a-z]*.py"))


# The slowest first, so a long suite doesn't start last on GitHub.
SLOWEST = ("updates", "deploys-servers", "databases", "deploys-projects", "domains-rules", "jobs", "backups", "engines",
           "domains-traffic", "deploys-services", "apps", "observe", "restarts", "recovery", "power", "standbys", "loss", "whole", "growth")
QUICK = {"basics": ("standalone", "single", "pair", "three")}
# Each is a job in e2e.yml, so it gets its own box on GitHub. A suite that isn't here goes to the cluster's.
AREAS = {
    "databases": ("databases", "engines", "standbys", "backups"),
    "deploys": ("deploys", "jobs", "apps", "github", "terraform"),
    "network": ("domains",),
    "outages": ("loss", "power", "recovery", "restarts", "whole"),
    "upgrades": ("upgrade",),
    "cluster": (),
}


def parse(name):
    """deploys-servers:three is the servers part of the deploys suite, on three servers."""
    suite, layout = name.split(":")
    suite, _, part = suite.partition("-")
    return suite, part, layout


def scenarios(suite, part, layout):
    module = importlib.import_module(f"suites.{suite}")
    starts = [*module.scenario.parts.values(), len(module.scenarios)]
    first = list(module.scenario.parts).index(part) if part else 0
    chosen = module.scenarios[:starts[0]] + module.scenarios[starts[first]:starts[first + 1]] if part else module.scenarios
    return [(title, body) for title, when, body in chosen if when(LAYOUTS[layout])]


def plan(quick=False):
    every = []
    for suite in SUITES:
        module = importlib.import_module(f"suites.{suite}")
        if getattr(module, "ON", None) and f"--on={module.ON}" not in sys.argv:
            continue
        for part in module.scenario.parts or [""]:
            every += [f"{suite}{part and '-'}{part}:{layout}" for layout in module.LAYOUTS if scenarios(suite, part, layout)]
    if not quick:
        return every
    kept = lambda suite, _, layout: layout in QUICK.get(suite, ("pair",)) or "pair" not in importlib.import_module(f"suites.{suite}").LAYOUTS
    return [name for name in every if kept(*parse(name))]


def choose(wanted, quick=False):
    every = plan(quick)
    chosen = set()
    for want in wanted or ["all"]:
        if want == "all":
            found = every
        elif want == "install":
            continue
        elif want.split("=")[0] == "changed":
            found = affected(every, plan(quick=True), want.partition("=")[2])
        else:
            found = [p for p in every if want in (p, p.split(":")[0], parse(p)[0], f"{parse(p)[0]}:{parse(p)[2]}")]
            if not found:
                sys.exit(f"nothing matches {want}; pick from {every}")
        chosen.update(found)
    return [p for p in every if p in chosen]


def run(name, only):
    suite, part, layout = parse(name)
    module = importlib.import_module(f"suites.{suite}")
    chosen = scenarios(suite, part, layout)
    layout = LAYOUTS[layout]
    results = []
    began = time.monotonic()
    options = module.bed(layout) if hasattr(module, "bed") else {}
    say(f"== {name.split(':')[0]} on {layout.name}")
    bed = None
    try:
        bed = beds.Bed(name.replace(":", "-"), servers=layout.servers, cluster=layout.cluster, **options)
        bed.layout = layout
        results.append(("the servers start and form the layout", None, time.monotonic() - began))
        say(f"  ok    up in {time.monotonic() - began:.0f}s")
    except Exception as error:
        traceback.print_exc()
        return [("the servers start and form the layout", str(error), time.monotonic() - began)], {}
    for title, body in chosen:
        if only and not any(text in title for text in only.split("|")):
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
    if "--older" in args:
        print(older())
        return
    if "--on=digitalocean" in args:
        import real
        real.use()
    chosen = choose([a for a in args if not a.startswith("--")], "--quick" in args)
    if "--list" in args or "--areas" in args:
        suite = lambda name: name.split(":")[0]
        size = lambda name: len(LAYOUTS[name.split(":")[1]].servers)
        slow = lambda name: SLOWEST.index(suite(name)) if suite(name) in SLOWEST else len(SLOWEST)
        chosen.sort(key=lambda name: (slow(name), -size(name)))
        area = lambda name: next((area for area, suites in AREAS.items() if parse(name)[0] in suites), "cluster")
        areas = {one: [name for name in chosen if area(name) == one] for one in AREAS}
        print(json.dumps({one: found for one, found in areas.items() if found} if "--areas" in args else chosen))
        return
    only = next((a.removeprefix("--only=") for a in args if a.startswith("--only=")), None)
    failed = []
    passed = 0
    for name in chosen:
        results, measured = run(name, only)
        LOGS.mkdir(parents=True, exist_ok=True)
        (LOGS / f"{name.replace(':', '-')}.json").write_text(json.dumps({
            "suite": name,
            "scenarios": [{"title": title, "failure": failure, "seconds": round(took, 1)} for title, failure, took in results],
            "measured": measured,
        }, indent=1))
        passed += sum(not failure for _, failure, _ in results)
        failed += [f"{name}: {title}: {failure}" for title, failure, _ in results if failure]
    print(f"\n{passed} passed, {len(failed)} failed")
    for line in failed:
        print(f"  FAIL {line[:700]}")
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
