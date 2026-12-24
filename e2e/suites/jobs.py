"""Scheduled jobs and migrations."""

from bed import check, until
from suites._shared import BUSYBOX, ask, client, pause, suite, web

LAYOUTS = ["single", "pair"]
scenarios, scenario = suite()


def job(name, script, extra):
    return f"""
[jobs.{name}]
image = "{BUSYBOX}"
command = ["sh", "-c", "{script}"]
{extra}
"""


def runs(bed, name):
    return next((j["runs"] for j in bed.main.api("GET", "/deploy/jobs")["jobs"] if j["name"] == name), [])


def start(bed, name):
    id = bed.main.api("POST", f"/deploy/jobs/{name}/run")["id"]
    return until(f"{name} to finish", lambda: next(r for r in runs(bed, name) if r["id"] == id and r["finished_at"]), 150)


@scenario("a scheduled job runs once each time it's due")
def scheduled(bed):
    bed.deploy(job("tick", "echo tock", 'schedule = "* * * * *"'))
    done = until("two scheduled runs", lambda: [r for r in runs(bed, "tick") if r["status"] == "succeeded"][1:] and runs(bed, "tick"), 170)
    due = [r["due"] for r in done if r["due"]]
    check(len(due) == len(set(due)), f"a run was started twice: {due}")
    check("tock" in done[-1]["log"], f"the log is {done[-1]['log']!r}")


@scenario("a job's exit code, log, timeout and overlap are kept")
def outcomes(bed):
    bed.deploy(
        job("good", "echo fine", 'schedule = "@yearly"')
        + job("bad", "echo oops; exit 3", 'schedule = "@yearly"')
        + job("slow", "sleep 200", 'schedule = "@yearly"\ntimeout = "1m"')
        + job("long", "sleep 15", 'schedule = "@yearly"')
    )
    good, bad = start(bed, "good"), start(bed, "bad")
    check(good["status"] == "succeeded" and good["exit"] == 0, f"good: {good}")
    check(bad["status"] == "failed" and bad["exit"] == 3 and "oops" in bad["log"], f"bad: {bad}")
    until("the failed job to raise an alert", lambda: any("bad" in str(a) for a in bed.alerts()), 60)
    slow = start(bed, "slow")
    check(slow["status"] == "timed_out", f"slow: {slow}")
    bed.main.api("POST", "/deploy/jobs/long/run")
    bed.main.api("POST", "/deploy/jobs/long/run", want=409)
    left = [n for s in bed.workers for n in s.sh("docker ps -a --format '{{.Names}}'").split() if "slow" in n]
    check(not left, f"the timed out job left {left}")


@scenario("a migration runs once before the services that need it")
def migration(bed):
    copies = min(2, bed.layout.workers)
    source = lambda version, script: (
        web("api", text=version, copies=copies) + client()
        + f'\n[jobs.migrate]\nfrom = "api"\ncommand = ["sh", "-c", "{script}"]\nbefore = ["api"]\n'
    )
    bed.deploy(source("v1", "echo migrated"))
    check([r["status"] for r in runs(bed, "migrate")] == ["succeeded"], f"it ran {runs(bed, 'migrate')}")
    ask(bed, "client", "http://api.innos:8080/", want="v1")
    release = bed.deploy(source("v2", "echo nope; exit 1"), wait=False)
    until("the failed migration to show", lambda: any(r["status"] == "failed" for r in runs(bed, "migrate")), 90)
    pause(5)
    ask(bed, "client", "http://api.innos:8080/", want="v1")
    check(bed.release(release["id"])["status"] != "done", "the deploy went on after a failed migration")
    bed.deploy(source("v3", "echo migrated again"))
    ask(bed, "client", "http://api.innos:8080/", want="v3")


@scenario("a job missed while every server was off runs once when they're back")
def missed(bed):
    bed.deploy(job("tick", "echo tock", 'schedule = "* * * * *"'))
    until("a first run", lambda: any(r["finished_at"] for r in runs(bed, "tick")), 90)
    newest = max(r["due"] or 0 for r in runs(bed, "tick"))
    for server in bed.servers.values():
        server.stop()
    pause(65)
    for server in bed.servers.values():
        server.start()
    done = until("the missed run", lambda: [r for r in runs(bed, "tick") if (r["due"] or 0) > newest and r["finished_at"]], 120)
    due = [r["due"] for r in done]
    check(len(due) == len(set(due)), f"a missed run was started twice: {due}")
