"""Updating innos on a running cluster, one server at a time, from an older version."""

import json

from bed import IMAGE, OLDER, PASSWORD, USER, check, run, until
from suites._shared import BUSYBOX, POSTGRES, ask, client, pause, psql, settled, suite, web

LAYOUTS = ["single", "pair", "three"]
STOP = True
scenarios, scenario = suite()

SERVICES = ("web", "client", "notes", "files", "main")
LONGEST_GAP = 20
LONGEST_GAP_SAVING = 60


def bed(layout):
    return {"image": OLDER}


def copies(bed):
    return min(2, bed.layout.workers)


def source(bed, text):
    synchronous = "synchronous = true" if copies(bed) > 1 else ""
    return (
        f'[databases.main]\nengine = "postgres"\ncopies = {copies(bed)}\n{synchronous}\n'
        + web(text=text, copies=copies(bed))
        + client(copies='"every"')
        + client("notes", image=POSTGRES, extra='databases = ["main"]\nsecrets = ["KEY"]')
        + client("files", extra='volumes = { data = "/data" }')
        + f'\n[jobs.tidy]\nimage = "{BUSYBOX}"\ncommand = ["echo", "tidied"]\nschedule = "@yearly"\n'
    )


def running(bed):
    """When each container started, so one that was restarted or replaced shows up."""
    found = {}
    for server in bed.workers:
        for service in SERVICES:
            for name in server.containers(service):
                found[server.name, name] = server.sh("docker inspect -f '{{.Id}} {{.State.StartedAt}}' " + name)
    return found


def keep_doing(server, service, script, log):
    server.inside(service, f"rm -f /tmp/stop {log}; (while [ ! -e /tmp/stop ]; do at=$(date +%s); echo \"$at $({script})\" >> {log}; sleep 0.5; done) >/dev/null 2>&1 &")


def longest_gap(lines, good):
    times = [int(at) for at, _, answer in (line.partition(" ") for line in lines) if good(answer)]
    check(len(times) > 5, f"hardly anything worked: {lines[-5:]}")
    ends = [int(lines[0].split()[0]), *times, int(lines[-1].split()[0])]
    return max(after - before for before, after in zip(ends, ends[1:]))


def run_job(bed):
    id = bed.main.api("POST", "/deploy/jobs/tidy/run")["id"]
    runs = lambda: next(j["runs"] for j in bed.main.api("GET", "/deploy/jobs")["jobs"] if j["name"] == "tidy")
    done = until("the job to finish", lambda: next(r for r in runs() if r["id"] == id and r["finished_at"]), 120)
    check(done["status"] == "succeeded", f"the job ended as {done}")


@scenario("the older version runs an app, a database, files and a job")
def before(bed):
    ids = [run("docker", "image", "inspect", "-f", "{{.Id}}", image).stdout for image in (OLDER, IMAGE)]
    check(ids[0] != ids[1], "both versions are the same image, so this would prove nothing")
    bed.main.api("PUT", "/deploy/services/notes/secrets/KEY", {"value": "kept"}, bed.token)
    bed.deploy(source(bed, "older"))
    settled(bed, copies=copies(bed))
    ask(bed, "client", "http://web.innos:8080/", want="older")
    until("the app to reach its database", lambda: psql(bed, "select 1", "notes") == "1", 60)
    psql(bed, "create table kept (n int primary key)", "notes")
    home = bed.where("files")[0]
    home.inside("files", "echo first > /data/x")
    home.api("POST", "/services/files/backups")
    home.inside("files", "echo second > /data/x")
    run_job(bed)
    bed.older = bed.view()["history"][0]["id"]


@scenario("servers update one by one while visitors and writes keep coming")
def one_by_one(bed):
    leader = bed.leader()
    order = sorted(bed.servers.values(), key=lambda server: (server.name == leader) == (bed.layout.name != "pair"))
    app = bed.where("notes")[0]
    writer = bed.writer("main").name
    steady = {place: started for place, started in running(bed).items() if "-web-" not in place[1]}
    forwarding = lambda: {server.name: set(server.sh("docker ps -q --no-trunc --filter label=innos.mesh.service").split()) for server in bed.workers}
    forwarders = forwarding()
    check(all(forwarders.values()), f"no server forwards connections between services: {forwarders}")

    for server in bed.workers:
        keep_doing(server, "client", "wget -qO- -T 5 http://web.innos:8080/ 2>&1 | tail -n 1", "/tmp/visits")
    keep_doing(app, "notes", 'n=$(($(wc -l < /tmp/saves) + 1)); PGCONNECT_TIMEOUT=5 psql "$DATABASE_URL" -Atqc "insert into kept values ($n) returning n" 2>/dev/null',
               "/tmp/saves")
    pause(5)
    for done, server in enumerate(order, 1):
        with bed.timed(f"seconds to update server {done}"):
            server.update()
            until("every server to be up", lambda: all(m["health"] == "up" for m in bed.members()), 120)
        if done == 1:
            bed.deploy(source(bed, "halfway"))
            ask(bed, "client", "http://web.innos:8080/", want="halfway")
        pause(5)
    for server in bed.workers:
        server.inside("client", "touch /tmp/stop")
    app.inside("notes", "touch /tmp/stop")
    pause(6)

    now = running(bed)
    changed = [place for place, started in steady.items() if now.get(place) != started]
    check(not changed, f"the update restarted {changed}")
    replaced = {name: len(ids - forwarding()[name]) for name, ids in forwarders.items() if ids - forwarding()[name]}
    check(not replaced, f"the update replaced what forwards connections between services, which cuts them off: {replaced}")
    check(bed.writer("main").name == writer, "the database moved to another server")
    for server in bed.workers:
        visits = server.inside("client", "cat /tmp/visits").splitlines()
        good = lambda answer: answer in ("older", "halfway")
        gap = longest_gap(visits, good)
        failed = sum(not good(line.partition(" ")[2]) for line in visits)
        bed.measure(f"visits from {server.name}", f"{failed} of {len(visits)} failed, longest gap {gap}s")
        check(gap <= LONGEST_GAP, f"visits from {server.name} failed for {gap}s, more than {LONGEST_GAP}s")

    saves = app.inside("notes", "cat /tmp/saves").splitlines()
    saved = {int(line.split()[1]) for line in saves if line.partition(" ")[2].isdigit()}
    left = {int(n) for n in psql(bed, "select n from kept", "notes").split()}
    check(saved <= left, f"{len(saved - left)} of {len(saved)} saved rows are gone: {sorted(saved - left)[:10]}")
    gap = longest_gap(saves, str.isdigit)
    bed.measure("rows saved during the update", len(saved))
    bed.measure("seconds without a saved row", gap)
    check(gap <= LONGEST_GAP_SAVING, f"nothing was saved for {gap}s, more than {LONGEST_GAP_SAVING}s")


@scenario("everything from before the update is still there")
def kept(bed):
    plan = bed.main.api("POST", "/dev/deploy/plan", {"source": source(bed, "halfway")}, bed.token)
    check(not plan.get("steps"), f"the new version wants to change what already runs: {json.dumps(plan)[:800]}")
    for server in bed.servers.values():
        reply = server.request("POST", "/api/login", {"username": USER, "password": PASSWORD})
        check(reply.status == 200, f"signing in to {server.name} answered {reply}")
    check(bed.where("notes")[0].inside("notes", "printenv KEY") == "kept", "the secret changed")
    check(any(release["id"] == bed.older for release in bed.view()["history"]), "the older deploys are gone from the history")
    home = bed.where("files")[0]
    check(home.inside("files", "cat /data/x") == "second", "the volume lost its files")
    backup = next(b for b in home.api("GET", "/backups") if b["service"] == "files" and b["kind"] == "manual")
    home.api("POST", f"/services/files/backups/{backup['id']}/restore")
    until("the older version's backup to be restored", lambda: home.inside("files", "cat /data/x") == "first", 60)


@scenario("the updated cluster deploys, runs jobs and rolls back to an older deploy")
def works(bed):
    bed.main.api("PUT", "/deploy/services/notes/secrets/KEY", {"value": "changed"}, bed.token)
    bed.deploy(source(bed, "newer") + client("extra"))
    ask(bed, "client", "http://web.innos:8080/", want="newer")
    until("the new secret to arrive", lambda: bed.where("notes")[0].inside("notes", "printenv KEY", check=False) == "changed", 60)
    run_job(bed)
    bed.main.api("POST", "/deploy/rollback", {"id": bed.older})
    ask(bed, "client", "http://web.innos:8080/", want="older", seconds=120)
    until("what the older deploy didn't have to go", lambda: not bed.where("extra"), 90)


@scenario("a standby from before the update takes over without losing a row", lambda layout: layout.fails_over)
def takes_over(bed):
    settled(bed)
    rows = lambda server: server.sql("main", "select count(*) from kept", inside="notes")
    writer, standby = bed.writer("main"), bed.standby("main")
    standby.admin()
    count = rows(writer)
    writer.stop(kill=True)
    until("the standby to take over", lambda: bed.writer("main", standby) is standby, 60)
    check(rows(standby) == count, f"the standby has {rows(standby)} of {count} rows")
    writer.start()
    until("every server to be up", lambda: all(m["health"] == "up" for m in bed.members()), 120)
    settled(bed)
