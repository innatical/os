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


def running(bed, name):
    """The servers with a running container of this job."""
    find = f"docker ps -q --filter label=innos.run --filter label=com.docker.compose.service={name}"
    return [server for server in bed.workers if server.sh(find)]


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
    left = running(bed, "slow")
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


def queued(bed, name):
    return bed.main.api("GET", f"/v1/jobs/{name}/runs")


@scenario("a service starts runs of a job, which wait in line and are tried again")
def on_demand(bed):
    script = "echo $INNOS_RUN_NUMBER of $INNOS_RUN_COUNT, $SIZE, try $INNOS_RUN_ATTEMPT; sleep 6; [ $INNOS_RUN_ATTEMPT = 2 ]"
    bed.deploy(client("app", extra='api = ["operate", "see"]')
               + job("resize", script, "on_demand = true\nparallel = 2\nretries = 2"))
    app = bed.where("app")[0]
    body = '{"count": 3, "key": "batch", "env": {"SIZE": "large"}}'
    ask_for = ("wget -qO- --header \"Authorization: Bearer $INNOS_TOKEN\" --header 'Content-Type: application/json' "
               f"--post-data '{body}' $INNOS_API_URL/jobs/resize/runs")
    first = until("the service to start the job", lambda: app.inside("app", ask_for, check=False), 60)
    check(app.inside("app", ask_for).count('"id"') == 3 and len(queued(bed, "resize")) == 3, f"asking twice started more: {first}")
    most = 0

    def finished():
        nonlocal most
        now = queued(bed, "resize")
        most = max(most, sum(run["status"] in ("pending", "running") for run in now))
        return now if all(run["finished_at"] for run in now) else None

    done = until("every run to finish", finished, 150, every=0.5)
    check([(run["status"], run["attempt"]) for run in done] == [("succeeded", 2)] * 3, f"the runs ended as {done}")
    check(most == 2, f"{most} runs were going at once")
    logs = sorted(run["log"].strip() for run in done)
    check(logs == [f"{number} of 3, large, try 2" for number in (1, 2, 3)], f"the logs are {logs}")


@scenario("a run that's stopped ends, and one in line never starts")
def stopped(bed):
    bed.deploy(job("long", "echo going; sleep 300", "on_demand = true"))
    ids = [run["id"] for run in bed.main.api("POST", "/v1/jobs/long/runs", {"count": 2})["runs"]]
    going = lambda: running(bed, "long") and next((run["id"] for run in queued(bed, "long") if run["status"] == "running"), None)
    first = until("a run to start", going, 90)
    second = next(id for id in ids if id != first)
    for id in (second, first):
        bed.main.api("DELETE", f"/v1/jobs/long/runs/{id}")
    until("both to be stopped", lambda: [run["status"] for run in queued(bed, "long")] == ["stopped"] * 2, 60)
    left = running(bed, "long")
    check(not left, f"the stopped run left {left}")
    waiting = next(run for run in queued(bed, "long") if run["id"] == second)
    check(waiting["started_at"] is None, f"the one in line ran: {waiting}")


@scenario("a run comes back on another server when its own is lost", lambda layout: layout.fails_over)
def lost(bed):
    bed.deploy(job("slow", "sleep 20; echo done", "on_demand = true\nretries = 1"))
    bed.main.api("POST", "/v1/jobs/slow/runs", {})
    where = until("the run to start", lambda: running(bed, "slow"), 90)[0]
    where.stop(kill=True)
    try:
        other = next(server for server in bed.servers.values() if server is not where)
        ended = lambda: next((r for r in other.api("GET", "/v1/jobs/slow/runs") if r["finished_at"]), None)
        run = until("the run to finish elsewhere", ended, 240)
        check((run["status"], run["attempt"]) == ("succeeded", 2) and run["server"] != where.hostname, f"it ended as {run}")
    finally:
        where.start()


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
