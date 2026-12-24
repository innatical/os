"""Cutting the power: whatever wasn't flushed to disk is gone, unlike after a killed process or container."""

import subprocess
import threading

from bed import check, until
from suites._shared import POSTGRES, ask, client, pause, suite, web

LAYOUTS = ["single", "three"]
scenarios, scenario = suite()


def bed(layout):
    return {"disk": "8G"}


def cut(servers):
    cuts = [threading.Thread(target=server.cut_power) for server in servers]
    for one in cuts:
        one.start()
    for one in cuts:
        one.join()


def back(bed, servers):
    for server in servers:
        server.start(wait=False)
    for server in servers:
        server.wait()
    until("every server to be up again", lambda: all(m["health"] == "up" for m in bed.members()), 120)


@scenario("a power cut loses what wasn't flushed, and only that")
def real(bed):
    """Without this, the rest could pass because nothing was ever at risk."""
    bed.main.sh("echo flushed > /home/flushed && sync /home/flushed && echo lost > /home/lost")
    cut([bed.main])
    back(bed, [bed.main])
    found = bed.main.sh("cat /home/flushed /home/lost 2>/dev/null", check=False)
    check(found == "flushed", f"after the cut the files hold {found!r}")


@scenario("what was just confirmed is still there")
def confirmed(bed):
    app = lambda tag: client("app", extra=f'secrets = ["KEY"]\nenv = {{ TAG = "{tag}" }}\nvolumes = {{ data = "/data" }}')
    bed.main.api("PUT", "/deploy/services/app/secrets/KEY", {"value": "first"}, bed.token)
    bed.deploy(app("1"))
    release = bed.deploy(app("2"))
    bed.main.api("PUT", "/deploy/services/app/secrets/KEY", {"value": "second"}, bed.token)
    made = bed.main.api("POST", "/dev/tokens", {"name": "late", "project": "late"}, bed.token)
    cut([bed.main])
    back(bed, [bed.main])
    check(bed.release(release["id"])["status"] == "done", f"the deploy was forgotten: {bed.view()['history'][:2]}")
    bed.main.api("GET", "/dev/projects/late", token=made["secret"], want=(200, 404))
    until("the service to run as it was deployed",
          lambda: bed.where("app") and bed.where("app")[0].inside("app", "printenv TAG KEY", check=False) == "2\nsecond", 120)


@scenario("a deploy that was under way finishes")
def under_way(bed):
    bed.deploy(web(text="start") + client())
    for turn, wait in enumerate((0, 1, 3, 6)):
        text = f"turn-{turn}"
        release = bed.deploy(web(text=text) + client() + client(f"extra-{turn}"), wait=False)
        pause(wait)
        cut([bed.main])
        back(bed, [bed.main])
        bed.finished(release["id"])
        ask(bed, "client", "http://web.innos:8080/", want=text)


@scenario("every row the database confirmed survives")
def rows(bed):
    bed.deploy('[databases.main]\nengine = "postgres"\n' + client(image=POSTGRES, extra='databases = ["main"]'))
    where = bed.where("client")[0]
    where.inside("client", 'psql "$DATABASE_URL" -c "create table kept (n int primary key)"')
    script = 'n=0; while :; do n=$((n+1)); psql "$DATABASE_URL" -qc "insert into kept values ($n)" && echo $n; done'
    writing = subprocess.Popen(["docker", "exec", where.container, "docker", "exec", where.containers("client")[0], "sh", "-c", script],
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    pause(8)
    servers = list(bed.servers.values())
    cut(servers)
    saved = [int(line) for line in writing.communicate(timeout=60)[0].split()]
    check(len(saved) > 10, f"only {len(saved)} rows were written")
    back(bed, servers)
    count = lambda: bed.where("client")[0].inside("client", f'psql "$DATABASE_URL" -AtXc "select count(*) from kept where n <= {saved[-1]}"', check=False)
    until("the database to answer", lambda: count().isdigit(), 180)
    check(int(count()) == len(saved), f"{len(saved)} rows were confirmed and {count()} are left")
    bed.measure("rows confirmed before the power went", len(saved))


@scenario("everything loses power at once, again and again")
def all_at_once(bed):
    servers = list(bed.servers.values())
    for turn in range(3):
        text = f"round-{turn}"
        release = bed.deploy(web(text=text) + client(), wait=False)
        pause(2 * turn)
        cut(servers)
        back(bed, servers)
        bed.finished(release["id"])
        ask(bed, "client", "http://web.innos:8080/", want=text)


@scenario("a server that loses power in the middle of an update doesn't hold up the next deploy", lambda layout: layout.workers > 1)
def middle_of_a_step(bed):
    lead = bed.leader()
    victim = next(s for s in bed.workers if s.name != lead and s is not bed.main)
    stuck = web("stuck", extra=f'on = "{victim.hostname}"').replace('http = "/"', 'http = "/missing"')
    bed.deploy(web(text="calm") + client())
    bed.deploy(web(text="calm") + client() + stuck, wait=False)
    until("the update to be under way", lambda: "stuck" in bed.view()["activity"]["rolling"] and victim.containers("stuck"), 60)
    cut([victim])
    back(bed, [victim])
    with bed.timed("a deploy after a server lost power mid-update", 90):
        bed.deploy(web(text="onward") + client())
    check(not bed.view()["activity"]["rolling"], "something is still waiting for the server that lost power")
    ask(bed, "client", "http://web.innos:8080/", want="onward")
