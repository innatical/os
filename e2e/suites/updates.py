"""How changes roll out: without downtime, side by side, and past whatever breaks."""

from bed import check, until
from suites._shared import BUSYBOX, POSTGRES, ask, client, suite, watch, web

LAYOUTS = ["single", "pair", "three"]
scenarios, scenario = suite()


@scenario("an update causes no downtime")
def no_downtime(bed):
    copies = min(2, bed.layout.workers)
    bed.deploy(web(text="one", copies=copies) + client())
    ask(bed, "client", "http://web.innos:8080/", want="one")
    seen = watch(bed, "client", "wget -qO- -T 3 http://web.innos:8080/", 90)
    bed.deploy(web(text="two", copies=copies) + client())
    ask(bed, "client", "http://web.innos:8080/", want="two")
    lines = [line.partition(" ")[2] for line in seen()]
    bad = [line for line in lines if line not in ("one", "two")]
    check(len(lines) > 5, f"only {len(lines)} requests were made")
    check(not bad, f"{len(bad)} of {len(lines)} requests failed: {bad[:3]}")


@scenario("an update that never gets healthy leaves the old version serving")
def bad_update(bed):
    broken = web(text="broken", copies=1).replace('http = "/"', 'http = "/missing"') + client()
    release = bed.deploy(broken, wait=False)
    until("the failure to be reported", lambda: bed.release(release["id"])["status"] == "failed", 300)
    ask(bed, "client", "http://web.innos:8080/", want="two")
    until("the alert to say why", lambda: any(a["key"] == "cluster:service:web:deploy" and "didn't stay running" in a["text"] for a in bed.alerts()), 30)
    bed.deploy(broken + client("bystander"), wait=False)
    until("another service to go ahead of the broken one", lambda: bed.where("bystander"), 60)
    with bed.timed("a fix while the broken version is still tried", 60):
        bed.deploy(web(text="fixed") + client())
        ask(bed, "client", "http://web.innos:8080/", want="fixed")
    until("the alert to resolve", lambda: not any(a["service"] == "web" for a in bed.alerts()), 60)


@scenario("a service whose compose file is lost is installed again with its data")
def lost_file(bed):
    before = web(text="fixed") + client()
    bed.deploy(before + client("store", extra='volumes = { data = "/data" }'))
    where = bed.where("store")[0]
    where.inside("store", "echo kept > /data/x")
    where.sh("rm /var/lib/innos/services/store/compose.yaml")
    until("it to be installed again", lambda: where.sh("ls /var/lib/innos/services/store/compose.yaml", check=False), 60)
    until("its data to be there", lambda: where.inside("store", "cat /data/x") == "kept", 60)
    bed.deploy(before)


@scenario("an image that doesn't exist is reported and the next deploy recovers")
def missing_image(bed):
    broken = web(text="fixed").replace(BUSYBOX, "busybox:no-such-tag") + client()
    bed.deploy(broken, wait=False)
    until("the failure to be reported", lambda: "web" in bed.view()["activity"]["failures"], 120)
    ask(bed, "client", "http://web.innos:8080/", want="fixed")
    bed.deploy(web(text="better") + client())
    ask(bed, "client", "http://web.innos:8080/", want="better")


@scenario("rolling back brings the earlier version back")
def rollback(bed):
    good = bed.view()["history"][0]["id"]
    bed.deploy(web(text="worse") + client())
    ask(bed, "client", "http://web.innos:8080/", want="worse")
    bed.main.api("POST", "/deploy/rollback", {"id": good})
    ask(bed, "client", "http://web.innos:8080/", want="better", seconds=120)


@scenario("a second deploy replaces one that's still going")
def replaced(bed):
    first = bed.deploy(web(text="slow") + client() + client("other"), wait=False)
    bed.deploy(web(text="quick") + client())
    check(bed.release(first["id"])["status"] in ("replaced", "done"), f"the first one is {bed.release(first['id'])}")
    ask(bed, "client", "http://web.innos:8080/", want="quick")
    until("the dropped service to be gone", lambda: not bed.where("other"), 90)


@scenario("a crashing service is restarted and a killed container comes back")
def crash(bed):
    server = bed.where("web")[0]
    server.sh("docker kill " + server.containers("web")[0])
    ask(bed, "client", "http://web.innos:8080/", want="quick", seconds=120)


@scenario("a hung copy is restarted when its check fails")
def hung(bed):
    bed.deploy(client("app", extra='tmpfs = ["/tmp"]\nhealth = { command = ["test", "!", "-e", "/tmp/hung"], interval = "2s", retries = 2 }'))
    server = bed.where("app")[0]
    server.inside("app", "touch /tmp/hung")
    until("the hung copy to restart", lambda: server.inside("app", "ls /tmp", check=False) == "" and server.containers("app"), 60)


@scenario("a service that never gets healthy holds up nothing else")
def side_by_side(bed):
    stuck = web("aaa-stuck").replace('http = "/"', 'http = "/missing"')
    bed.deploy(web(text="before") + client())
    first = bed.deploy(web(text="before") + client() + stuck, wait=False)
    until("the stuck service to be tried", lambda: "aaa-stuck" in bed.view()["activity"]["rolling"], 60)
    with bed.timed("another service during a stuck rollout", 45):
        bed.deploy(web(text="during") + client() + client("bystander") + stuck, wait=False)
        ask(bed, "client", "http://web.innos:8080/", want="during")
        until("the new service to run", lambda: bed.where("bystander"), 60)
    check("aaa-stuck" in bed.view()["activity"]["rolling"], "the stuck rollout ended early, so this proved nothing")
    check(bed.release(first["id"])["status"] == "replaced", f"the first deploy is {bed.release(first['id'])}")
    with bed.timed("dropping the stuck service", 60):
        bed.deploy(web(text="after") + client())
        until("the stuck service to be gone", lambda: not bed.where("aaa-stuck"), 60)


def together(text, copies=1, setup="true", proxy=""):
    """A service whose page is written by a container that runs first, and served by one beside it."""
    return f"""
[services.duo]
image = "{BUSYBOX}"
command = ["sleep", "infinity"]
port = 8080
copies = {copies}
init = true
scratch = {{ page = "/page" }}

[services.duo.with.setup]
image = "{BUSYBOX}"
command = ["sh", "-c", "echo {text} > /out/index.html && {setup}"]
first = true
scratch = {{ page = "/out" }}

[services.duo.with.proxy]
image = "{BUSYBOX}"
command = ["httpd", "-f", "-p", "8080", "-h", "/www"]
init = true
health = {{ http = "/", port = 8080, interval = "2s", retries = 2 }}
scratch = {{ page = "/www" }}
{proxy}
"""


@scenario("containers beside a service start, scale, fail and update with it")
def beside(bed):
    parts = lambda server: sorted(server.sh("docker ps --format '{{.Names}}' | grep ^innos-duo-", check=False).split())
    running = lambda: [name for server in bed.workers for name in parts(server)]
    bed.deploy(together("one") + client())
    ask(bed, "client", "http://duo.innos:8080/", want="one")
    main = next(name for name in running() if ".proxy" not in name)
    where = next(server for server in bed.workers if main in parts(server))
    check(where.sh(f"docker exec {main} wget -qO- http://localhost:8080/").strip() == "one", "they don't share a network")

    where.sh(f"docker restart -t 1 {main}")
    until("the proxy to join the restarted copy", lambda: where.sh(f"docker exec {main} wget -qO- -T 2 http://localhost:8080/", check=False).strip() == "one", 60)

    kept = running()
    bed.deploy(together("one", copies=3) + client())
    until("three copies with their proxies", lambda: len(running()) == 6, 60)
    check(set(kept) <= set(running()), f"scaling replaced a copy: {kept} became {running()}")

    seen = watch(bed, "client", "wget -qO- -T 2 http://duo.innos:8080/", 60)
    bed.deploy(together("two", copies=3) + client())
    ask(bed, "client", "http://duo.innos:8080/", want="two")
    until("the old copies to go", lambda: len(running()) == 6, 60)
    release = bed.deploy(together("three", copies=3, setup="exit 1") + client(), wait=False)
    until("the deploy to fail", lambda: bed.release(release["id"])["status"] == "failed", 180)
    ask(bed, "client", "http://duo.innos:8080/", want="two")
    answers = {line.split(" ", 1)[1] for line in seen()}
    check(answers <= {"one", "two"}, f"some requests failed: {answers}")

    bed.deploy(together("two", copies=1) + client())
    until("one copy to stay", lambda: len(running()) == 2, 60)
    folders = [line for server in bed.workers for line in server.sh("docker volume ls -q | grep ^innos-duo_", check=False).split()]
    check(len(folders) == 1, f"scratch folders were left behind: {folders}")


@scenario("many services roll out at once")
def many_at_once(bed):
    names = [f"batch-{n}" for n in range(8)]
    source = lambda tag: "".join(client(name, extra=f'env = {{ TAG = "{tag}" }}') for name in names)
    with bed.timed("installing eight services"):
        bed.deploy(source("1"))
    with bed.timed("updating eight services", 90):
        bed.deploy(source("2"))
    for name in names:
        check(bed.where(name)[0].inside(name, "printenv TAG") == "2", f"{name} wasn't updated")


@scenario("a service starts after the database it uses")
def database_first(bed):
    needs = client("api", image=POSTGRES, extra='databases = ["store"]').replace(
        '["sleep", "infinity"]', """["sh", "-c", 'psql "$DATABASE_URL" -c "select 1" && exec sleep infinity']""")
    release = bed.deploy('[databases.store]\nengine = "postgres"\n' + needs, wait=False)
    failures = {}

    def done():
        view = bed.view()
        # After the lead moves, the new leader waits for work the old one started.
        failures.update({name: text for name, text in view["activity"]["failures"].items() if not text.endswith("so this waits")})
        return next(r for r in view["history"] if r["id"] == release["id"])["status"] == "done"

    until("the deploy to finish", done, 240)
    check(not failures, f"something failed on the way: {failures}")
    def made(service):
        where = bed.where(service)[0]
        return where.sh("docker inspect -f '{{.Created}}' " + where.containers(service)[0])

    check(made("api") > made("store"), "the service was started before its database")
