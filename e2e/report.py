#!/usr/bin/env python3
"""One report of a whole run on GitHub: python3 e2e/report.py <folder with every suite's results>

E2E_AREAS          what ran, from run.py --areas
GITHUB_RUN_ID      whose jobs to link to
"""

import json
import os
import subprocess
import sys
from datetime import datetime
from pathlib import Path

sys.dont_write_bytecode = True

from layouts import LAYOUTS

SLOWEST = 10
LONGEST_ERROR = 600


def read_jobs(repository, run):
    path = f"repos/{repository}/actions/runs/{run}/jobs?per_page=100"
    lines = subprocess.run(["gh", "api", "--paginate", path, "--jq", ".jobs[]"], capture_output=True, text=True, check=True).stdout
    # A release calls this workflow, and then its name comes first: "e2e / power:three".
    return {job["name"].split(" / ")[-1]: job for job in map(json.loads, lines.splitlines())}


def lasted(seconds):
    return f"{seconds:.0f}s" if seconds < 60 else f"{seconds / 60:.0f}m"


def cell(name, results, jobs):
    job, result = jobs.get(name, {}), results.get(name)
    link = lambda text: f"[{text}]({job['html_url']})" if job.get("html_url") else text
    if not result:
        return "➖" if job.get("conclusion") in (None, "skipped", "cancelled") else f"❌ {link('no results')}"
    failed = sum(bool(s["failure"]) for s in result["scenarios"])
    took = lasted(sum(s["seconds"] for s in result["scenarios"]))
    if failed:
        return f"❌ {link(f'{failed} failed')}"
    return f"{'✅' if job.get('conclusion', 'success') == 'success' else '❌'} {link(took)}"


def table(head, rows):
    return "\n".join(["| " + " | ".join(row) + " |" for row in (head, ["---"] * len(head), *rows)])


def report(areas, results, jobs):
    names = [name for found in areas.values() for name in found]
    tests = [(name, s) for name in names if name in results for s in results[name]["scenarios"]]
    failures = [(name, s) for name, s in tests if s["failure"]]
    others = [job for name, job in jobs.items() if job["conclusion"] in ("failure", "timed_out") and (name not in names or name not in results)]
    bad = len({name for name, _ in failures} | {job["name"] for job in others})
    when = lambda key: [datetime.fromisoformat(job[key]) for job in jobs.values() if job.get(key) and job["conclusion"] not in (None, "skipped")]
    took = f" in {lasted((max(when('completed_at')) - min(when('started_at'))).total_seconds())}" if when("completed_at") else ""

    title = "✅ Everything passed" if all(name in results for name in names) else "➖ Some suites didn't run"
    if bad:
        title = f"❌ {bad} {'job' if bad == 1 else 'jobs'} failed"
    parts = [f"# {title}",
             f"{len(tests) - len(failures)} of {len(tests)} tests passed in {len(results)} of {len(names)} suites{took}."]
    for job in others:
        parts.append(f"**[{job['name']}]({job['html_url']})** ended without results.")
    for name, s in failures:
        shown = f"[{name}]({jobs[name]['html_url']})" if name in jobs else name
        text = s["failure"][:LONGEST_ERROR].replace("~~~", "")
        parts.append(f"**{shown}: {s['title']}**\n~~~\n{text}\n~~~")

    layouts = [layout for layout in LAYOUTS if any(name.split(":")[1] == layout for name in names)]
    for area, found in areas.items():
        used = [layout for layout in layouts if any(name.split(":")[1] == layout for name in found)]
        suites = sorted({name.split(":")[0] for name in found})
        rows = [[suite, *(cell(f"{suite}:{layout}", results, jobs) if f"{suite}:{layout}" in found else "" for layout in used)] for suite in suites]
        parts.append(f"### {area.capitalize()}\n\n" + table(["", *used], rows))

    slowest = sorted(tests, key=lambda test: -test[1]["seconds"])[:SLOWEST]
    if slowest:
        parts.append("### Slowest tests\n\n" + table(["Suite", "Test", "Took"], [[name, s["title"], lasted(s["seconds"])] for name, s in slowest]))
    measured = [[name, what, str(value)] for name in names for what, value in results.get(name, {}).get("measured", {}).items()]
    if measured:
        parts.append(f"<details><summary>Measured</summary>\n\n{table(['Suite', 'What', ''], measured)}\n\n</details>")
    return "\n\n".join(parts) + "\n"


def main():
    results = {}
    for path in sorted(Path(sys.argv[1]).glob("**/*.json")):
        try:
            found = json.loads(path.read_text())
        except ValueError:
            continue
        if isinstance(found, dict) and "scenarios" in found:
            results[found["suite"]] = found
    text = report(json.loads(os.environ["E2E_AREAS"]), results, read_jobs(os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_RUN_ID"]))
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a") as out:
            out.write(text)
    else:
        print(text)


if __name__ == "__main__":
    main()
