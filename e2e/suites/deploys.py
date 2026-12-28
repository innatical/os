"""Everything the deploy file promises for a cluster's own services."""

import json
import re
import time

from bed import PASSWORD, PYTHON, RCLONE, USER, Refused, check, docker, until
from suites._shared import BUSYBOX, ask, client, settled, suite, watch, web

LAYOUTS = ["single", "pair", "three"]
DISK = "/etc/innos/disk-space"
scenarios, scenario = suite()

many = lambda layout: layout.workers > 1


def bed(layout):
    """Docker only needs the toolkit's hook to pass GPUs on, so each server can pretend to have two."""
    return {"env": {"INNOS_NVIDIA_GPUS": "/etc/innos/gpus", "INNOS_DISK_SPACE": DISK},
            "files": {"usr/local/bin/nvidia-container-runtime-hook": "#!/bin/sh\n", "etc/innos/gpus/0": "", "etc/innos/gpus/1": ""}}


scenario.part("services")


@scenario("files with mistakes are refused and change nothing")
def mistakes(bed):
    bed.deploy(web())
    before = bed.view()["history"][0]["id"]
    bad = {
        "not toml": "[services.web",
        "an unknown field": '[services.web]\nimage = "a"\ncolor = "red"',
        "no image": "[services.web]\nport = 80",
        "a bad name": '[services."Not OK"]\nimage = "a"',
        "an unknown engine": '[databases.main]\nengine = "oracle"',
        "a database nobody has": '[services.web]\nimage = "a"\ndatabases = ["ghost"]',
        "a job without a time": '[jobs.x]\nimage = "a"\ncommand = ["a"]',
        "a bad schedule": '[jobs.x]\nimage = "a"\nschedule = "61 * * * *"',
        "a job from nothing": '[jobs.x]\nfrom = "ghost"\nschedule = "@daily"',
        "the same name twice": '[services.x]\nimage = "a"\n[databases.x]\nengine = "redis"',
        "no copies": '[services.web]\nimage = "a"\ncopies = 0',
        "too much memory asked in words": '[services.web]\nimage = "a"\nmemory = "lots"',
    }
    taken = []
    for what, source in bad.items():
        reply = bed.main.request("PUT", "/api/dev/deploy", {"source": source}, bed.token)
        if not 400 <= reply.status < 500:
            taken.append(f"{what} ({reply.status})")
    check(not taken, f"these were taken: {taken}")
    check(bed.view()["history"][0]["id"] == before, "a refused file made a release")
    check(bed.where("web"), "a refused file stopped a service")


@scenario("a plan says what would change without changing it")
def plans(bed):
    plan = bed.main.api("POST", "/dev/deploy/plan", {"source": web() + client("extra")}, bed.token)
    check("extra" in str(plan), f"the plan doesn't mention the new service: {plan}")
    same = bed.main.api("POST", "/dev/deploy/plan", {"source": web()}, bed.token)
    check(not same.get("steps"), f"an unchanged file plans work: {same}")
    check(not bed.where("extra"), "planning installed something")


@scenario("deploying the same file again restarts nothing")
def same_again(bed):
    server = bed.where("web")[0]
    started = lambda: server.sh("docker inspect -f '{{.State.StartedAt}}' " + server.containers("web")[0])
    before = started()
    bed.deploy(web())
    check(started() == before, "the container was replaced")


@scenario("secrets, env, volumes and limits reach the container")
def container_options(bed):
    source = client("app", extra='''
env = { GREETING = "hi ${NAME}", PLAIN = "a b 'c' $HOME" }
secrets = ["NAME"]
volumes = { data = "/data" }
tmpfs = ["/scratch"]
read_only = true
memory = "64m"
cpus = 0.5
workdir = "/data"
user = "1000"
capabilities = ["NET_BIND_SERVICE"]
''')
    release = bed.deploy(source, wait=False)
    until("the deploy to say what it needs", lambda: "NAME" in str(bed.view()["vaults"]), 60)
    check(not bed.where("app"), "it started without its secret")
    bed.main.api("PUT", "/deploy/services/app/secrets/NAME", {"value": "Ada \"L\" $x"}, bed.token)
    bed.finished(release["id"])
    where = bed.where("app")[0]
    look = lambda script: where.inside("app", script, check=False)
    check(look("printenv GREETING") == 'hi Ada "L" $x', f"GREETING is {look('printenv GREETING')!r}")
    check(look("printenv PLAIN") == "a b 'c' $HOME", f"PLAIN is {look('printenv PLAIN')!r}")
    check(look("id -u") == "1000" and look("pwd") == "/data", "wrong user or folder")
    check("ok" in look("echo x > /scratch/a && echo ok") and "ok" not in look("echo x > /a && echo ok"), "read_only or tmpfs is wrong")
    spec = where.sh("docker inspect " + where.containers("app")[0])
    for part in ('"Memory": 67108864', '"NanoCpus": 500000000', "no-new-privileges", "NET_BIND_SERVICE"):
        check(part in spec, f"{part} isn't in the container's settings")


@scenario("changing a secret restarts only what uses it")
def secret_change(bed):
    bed.main.api("PUT", "/deploy/services/app/secrets/NAME", {"value": "Grace"}, bed.token)
    until("the new secret to arrive", lambda: bed.where("app")[0].inside("app", "printenv GREETING") == "hi Grace", 120)


@scenario("a volume keeps its data through updates")
def volume_update(bed):
    source = lambda tag: client("store", extra=f'volumes = {{ data = "/data" }}\nenv = {{ TAG = "{tag}" }}')
    bed.deploy(source("1"))
    where = bed.where("store")[0]
    where.inside("store", "echo kept > /data/x")
    bed.deploy(source("2"))
    check(bed.where("store") == [where], "a service with a volume changed servers")
    check(where.inside("store", "cat /data/x; printenv TAG") == "kept\n2", "the data or the update is missing")


@scenario("numbered copies each get their own number")
def numbered(bed):
    bed.deploy(client("shard", copies=4, extra='numbered = true\nenv = { SHARD = "${INNOS_COPY}/${INNOS_COPIES}" }'))
    def numbers():
        found = []
        for server in bed.workers:
            for name in server.containers("shard"):
                found.append(server.sh(f"docker exec {name} printenv SHARD"))
        return sorted(found) == ["0/4", "1/4", "2/4", "3/4"]
    until("each number to run once", numbers, 120)


def named(tag, copies, command="true", extra=""):
    return f"""
[services.crowd]
image = "busybox:1.37"
command = ["sh", "-c", "{command} && mkdir -p /tmp/w && echo {tag} $(hostname) > /tmp/w/index.html && exec httpd -f -p 8080 -h /tmp/w"]
port = 8080
copies = {copies}
init = true
health = {{ http = "/", interval = "2s", retries = 2 }}
{extra}
"""


def crowd(bed):
    return {(s.name, name) for s in bed.workers for name in s.containers("crowd")}


@scenario("every copy on a shared server gets traffic")
def crowded(bed):
    bed.deploy(named("one", 6) + client())
    until("six copies", lambda: len(crowd(bed)) == 6, 180)
    counts = sorted(len(s.containers("crowd")) for s in bed.workers)
    check(counts[-1] - counts[0] <= 1, f"the copies are spread {counts}")
    home = bed.where("client")[0]
    here = len(home.containers("crowd"))
    ask(bed, "client", "http://crowd.innos:8080/", want="one")
    seen = home.inside("client", "for i in $(seq 40); do wget -qO- -T 5 http://crowd.innos:8080/; done").splitlines()
    check(len(seen) == 40, f"only {len(seen)} of 40 requests worked")
    check(len(set(seen)) >= here, f"{len(set(seen))} copies answered, with {here} on the client's own server")


@scenario("changing how many copies run leaves the others alone")
def resized(bed):
    before = crowd(bed)
    bed.deploy(named("one", 8) + client())
    until("eight copies", lambda: len(crowd(bed)) == 8, 180)
    check(before <= crowd(bed), "copies restarted to make room for more")
    bed.deploy(named("one", 4) + client())
    until("four copies", lambda: len(crowd(bed)) == 4, 180)


@scenario("copies that share a server update without a failed request")
def rolled(bed):
    seen = watch(bed, "client", "wget -qO- -T 5 http://crowd.innos:8080/ || echo failed", 90)
    bed.deploy(named("two", 4) + client())
    until("the new version everywhere", lambda: len(crowd(bed)) == 4 and all(
        s.sh(f"docker exec {name} cat /tmp/w/index.html").startswith("two") for s in bed.workers for name in s.containers("crowd")
    ), 180)
    lines = seen()
    bad = [line for line in lines if " one " not in line and " two " not in line]
    check(lines and not bad, f"{len(bad)} of {len(lines)} requests failed: {bad[:3]}")


@scenario("a version that never works leaves the old copies running")
def broken(bed):
    before = crowd(bed)
    bed.deploy(named("three", 4, command="false") + client(), wait=False)
    until("the deploy to fail", lambda: bed.view()["activity"]["failures"].get("crowd"), 300)
    check(crowd(bed) == before, "a broken version replaced copies that worked")
    ask(bed, "client", "http://crowd.innos:8080/", want="two")
    bed.deploy(named("two", 4) + client())


@scenario("reached_by keeps other services out")
def reached_by(bed):
    bed.deploy(web(extra='reached_by = ["friend"]') + client("friend") + client("stranger"))
    ask(bed, "friend", "http://web.innos:8080/", want="hello")
    reply = bed.where("stranger")[0].inside("stranger", "wget -qO- -T 5 http://web.innos:8080/ && echo reached", check=False)
    check("reached" not in reply, "a service that isn't listed got in")
    target = bed.where("web")[0]
    address = target.sh("docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' " + target.containers("web")[0]).split()
    for ip in address:
        for server in bed.where("stranger"):
            direct = server.inside("stranger", f"wget -qO- -T 3 http://{ip}:8080/ && echo reached", check=False)
            check("reached" not in direct, f"a service that isn't listed got in at {ip}")


@scenario("reaches keeps a service from connecting to anything else")
def reaches(bed):
    page = ["busybox:1.37", "sh", "-c", "mkdir /w && echo outside > /w/index.html && httpd -f -p 9000 -h /w & exec httpd -f -p 9001 -h /"]
    helper = bed.helper("mail", "--network-alias", "mail.example.com", *page)
    address = docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", helper).stdout.strip()
    kept = lambda reaches: client("kept", copies=min(2, bed.layout.workers), extra=f"reaches = {reaches}\nport = 8080").replace(
        '["sleep", "infinity"]', '["sh", "-c", "mkdir /w && echo kept > /w/index.html && exec httpd -f -p 8080 -h /w"]')
    rest = web() + client("other", extra="port = 8080").replace(
        '["sleep", "infinity"]', '["sh", "-c", "mkdir /w && echo other > /w/index.html && exec httpd -f -p 8080 -h /w"]')
    def got(server, url):
        return server.inside("kept", f"wget -qO- -T 5 {url} && echo reached", check=False)
    bed.deploy(rest + kept('["web", "mail.example.com:9000"]'))
    for server in bed.where("kept"):
        until("the service it lists", lambda: "hello" in got(server, "http://web.innos:8080/"), 60)
        until("the domain it lists", lambda: "outside" in got(server, "http://mail.example.com:9000/"), 60)
        for url in ("http://mail.example.com:9001/", f"http://{address}:9000/", "http://other.innos:8080/"):
            check("reached" not in got(server, url), f"it reached {url}")
    ask(bed, "other", "http://kept.innos:8080/", want="kept")
    bed.deploy(rest + kept('["internet"]'))
    for server in bed.where("kept"):
        until("everything outside", lambda: "outside" in got(server, f"http://{address}:9000/"), 60)
        check("reached" not in got(server, "http://web.innos:8080/"), "it reached a service it doesn't list")
    bed.deploy(rest + kept("[]"))
    for server in bed.where("kept"):
        check("reached" not in got(server, f"http://{address}:9000/"), "it still reached outside")
    until("the old ways out to go", lambda: not any(
        s.sh("docker ps --all --quiet --filter name=innos-out-") for s in bed.workers), 60)


@scenario("no GPU is given to two copies")
def gpus(bed):
    total = 2 * len(bed.workers)
    held = lambda: [(s.name, gpu) for s in bed.workers for service in ("model", "other") for name in s.containers(service)
                    for gpu in s.sh(f"docker exec {name} sh -c \"tr '\\0' '\\n' < /proc/1/environ | sed -n s/^NVIDIA_VISIBLE_DEVICES=//p\"", check=False).split(",") if gpu]
    model = lambda copies, version="1": client("model", copies=copies, extra=f'gpus = 1\nenv = {{ VERSION = "{version}" }}')
    bed.deploy(model(total - 1) + client("other", extra="gpus = 1"))
    until("every GPU to be used once", lambda: len(held()) == total and len(set(held())) == total, 120)
    bed.deploy(model(total - 1, "2") + client("other", extra="gpus = 1"))
    check(len(held()) == total and len(set(held())) == total, f"after an update they hold {held()}")
    bed.deploy(model(total) + client("other", extra="gpus = 1"), wait=False)
    until("the plan to say why one waits", lambda: any("GPU" in n["text"] for n in bed.view()["plan"]["notes"]), 60)
    seen = held()
    check(len(set(seen)) == len(seen), f"with too many copies they hold {seen}")
    bed.deploy(model(1))


scenario.part("servers")

PROVIDER = r"""
import http.server, json, re
disks = {}
class Disks(http.server.BaseHTTPRequestHandler):
    def answer(self, body, status=200):
        self.send_response(status)
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())
    def show(self, disk):
        self.answer(disk or {}, 200 if disk else 404)
    def handle_one(self):
        if self.headers["Authorization"] != "Bearer e2e":
            return self.answer({"error": "the token is wrong"}, 401)
        sent = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
        if self.path == "/machines/find":
            return self.answer({"id": sent["name"], "zone": "here", "slots": 3})
        if self.path == "/disks" and self.command == "POST":
            free = next(d for n in range(57, 63) if (d := f"/dev/loop{n}") not in [had["device"] for had in disks.values()])
            return self.show(disks.setdefault(sent["name"], {"id": sent["name"], "size": sent["size"], "attached_to": [], "device": free}))
        if found := re.fullmatch(r"/disks\?name=([^&]+)&zone=here", self.path):
            return self.show(disks.get(found[1]))
        _, _, id, *what = self.path.split("/")
        disk = disks.get(id)
        if self.command == "DELETE":
            return self.answer({"ok": disks.pop(id, None) is not None})
        if disk and what == ["attach"]:
            if disk["attached_to"] not in ([], [sent["machine"]]):
                return self.answer({"error": f"it's still on {disk['attached_to']}"}, 409)
            disk["attached_to"] = [sent["machine"]]
        if disk and what == ["detach"]:
            disk["attached_to"] = [m for m in disk["attached_to"] if m != sent["machine"]]
        if disk and what == ["resize"]:
            disk["size"] = sent["size"]
        self.show(disk)
    do_GET = do_POST = do_DELETE = handle_one
http.server.ThreadingHTTPServer(("", 8080), Disks).serve_forever()
"""
PROVIDED = f"""
[disks.acme]
service = "disks"
token = "${{DISKS_TOKEN}}"

[services.disks]
image = "{PYTHON}"
command = ["python3", "-Iuc", {json.dumps(PROVIDER)}]
port = 8080
background = true
init = true
"""


@scenario("a disk from someone's own provider follows its service", many)
def provider(bed):
    first, second = bed.workers[:2]
    device = "/dev/loop57"
    first.sh(f"truncate -s 1100M /var/lib/e2e-disk; [ -b {device} ] || mknod {device} b 7 57; losetup {device} /var/lib/e2e-disk")
    second.sh(f"[ -b {device} ] || mknod {device} b 7 57")
    volumes = 'volumes = { data = { path = "/data", disk = "1g", provider = "acme" } }'
    source = lambda on: PROVIDED + client("files", extra=f'on = "{on.hostname}"\n{volumes}')
    try:
        bed.main.api("POST", "/secrets/server", {"name": "DISKS_TOKEN", "value": "e2e"})
        bed.deploy(source(first), seconds=300)
        tried = bed.main.api("POST", "/deploy/disks/providers/acme/try", {"server": second.hostname})
        check(all(step["problem"] is None for step in tried["steps"]), f"trying the provider said {tried}")
        first.inside("files", "echo kept > /data/note")
        check(device in first.sh("cat /proc/mounts"), "the volume isn't on the disk")
        bed.deploy(source(second), seconds=300)
        until("the service to move with its disk", lambda: bed.where("files") == [second], 180)
        check(second.inside("files", "cat /data/note") == "kept", "the disk came without its data")
        check(device not in first.sh("cat /proc/mounts"), "the disk is still mounted on the old server")
    finally:
        bed.deploy(client("app"), seconds=300)
        for server in (first, second):
            server.sh(f"umount {device}", check=False)
        first.sh(f"losetup -d {device}", check=False)


@scenario("each copy of a database has its own disk, and the last one moves with its disk", many)
def database_disks(bed):
    devices = ["/dev/loop57", "/dev/loop58"]
    for server in bed.workers:
        for number, device in enumerate(devices, 57):
            server.sh(f"[ -b {device} ] || mknod {device} b 7 {number}")
    for device in devices:
        bed.workers[0].sh(f"file=/var/lib/e2e-{device[5:]}; truncate -s 10300M $file; losetup {device} $file")
    source = lambda copies, on: PROVIDED + f"""
[databases.stored]
engine = "postgres"
version = "18"
copies = {copies}
disk = {{ size = "10g", provider = "acme" }}
on = {json.dumps([server.hostname for server in on])}
"""
    mounts = lambda server: {d for d in devices if f"{d} " in server.sh("cat /proc/mounts")}
    disks = lambda: [d for d in bed.main.api("GET", "/deploy/disks") if d["service"] == "stored"]
    delete = lambda disk: bed.main.request("DELETE", f"/api/deploy/disks/{disk['name']}", token=bed.main.admin()).status
    try:
        bed.main.api("POST", "/secrets/server", {"name": "DISKS_TOKEN", "value": "e2e"}, want=(200, 201, 202, 204, 409))
        bed.deploy(source(2, bed.workers[:2]), seconds=400)
        settled(bed, "stored")
        check([len(mounts(s)) for s in bed.where("stored")] == [1, 1], f"the disks are {disks()}")
        check(len(disks()) == 2 and all(d["used"] for d in disks()), f"the disks are {disks()}")
        writer, standby = bed.writer("stored"), bed.standby("stored")
        writer.sql("stored", "create table notes (text text); insert into notes values ('kept')")
        until("the standby to have it", lambda: standby.sql("stored", "select text from notes", check=False) == "kept", 60)
        bed.deploy(source(1, [writer]), seconds=300)
        until("one copy", lambda: bed.where("stored") == [writer], 120)
        [spare] = until("the other disk to be free", lambda: [d for d in disks() if not d["used"]], 60)
        check(delete(next(d for d in disks() if d["used"])) == 409, "a disk that's in use could be deleted")
        check(delete(spare) == 204, "the free disk couldn't be deleted")
        bed.deploy(source(1, [standby]), seconds=300)
        until("the database to move with its disk", lambda: bed.where("stored") == [standby], 180)
        until("its data", lambda: standby.sql("stored", "select text from notes", check=False) == "kept", 60)
        check(len(mounts(standby)) == 1 and not mounts(writer), "the disk isn't only on its new server")
        check(len(disks()) == 1, f"the disks are {disks()}")
        [free] = set(devices) - mounts(standby)
        standby.sh(f"dd if=/dev/zero of={free} bs=1M count=16 conv=fsync")
        bed.deploy(source(2, bed.workers[:2]), seconds=400)
        settled(bed, "stored")
        until("the new copy on a server that had another disk to have the data", lambda: writer.sql("stored", "select text from notes", check=False) == "kept", 60)
        check(mounts(writer) == {free}, f"the new copy is on {mounts(writer)}")
        until("a backup to start", lambda: writer.request("POST", "/api/services/stored/backups", token=writer.admin()).status < 300, 60)
        until("the backup", lambda: any(b["service"] == "stored" for b in writer.api("GET", "/backups")), 90)
    finally:
        bed.deploy(client("app"), seconds=300)
        for device in devices:
            for server in bed.workers:
                server.sh(f"umount {device}", check=False)
            bed.workers[0].sh(f"losetup -d {device}", check=False)


@scenario("copies on different servers and a job share a folder on a file server", many)
def shared(bed):
    bed.helper("nas", RCLONE, "serve", "nfs", "--addr", ":2049", "--vfs-cache-mode", "writes", "/srv")
    volumes = lambda extra="": f'volumes = {{ media = {{ path = "/media", shared = "nfs://nas:2049/", version = 3{extra} }} }}'
    source = client("app", copies=2, extra=volumes()) + f"""
[jobs.count]
image = "{BUSYBOX}"
command = ["sh", "-c", "ls /media; touch /media/no || echo refused"]
on_demand = true
{volumes(", read_only = true")}
"""
    try:
        bed.deploy(source)
        on = until("both copies to run", lambda: len(bed.where("app")) == 2 and bed.where("app"), 120)
        on[0].inside("app", "echo hello > /media/note")
        until("the other copy to see the file", lambda: on[1].inside("app", "cat /media/note", check=False) == "hello", 90)
        bed.main.api("POST", "/v1/jobs/count/runs", {})
        run = until("the job to finish", lambda: next((r for r in bed.main.api("GET", "/v1/jobs/count/runs") if r["finished_at"]), None), 120)
        check("note" in run["log"] and "refused" in run["log"], f"the job saw {run}")
        backups = lambda: [b for b in bed.main.api("GET", "/backups") if b["service"] == "app"]
        check(not backups(), "shared storage was backed up")
    finally:
        bed.deploy(client("app"))
    until("the service to go", lambda: len(bed.where("app")) == 1, 60)
    check(docker("exec", f"{bed.name}-nas", "cat", "/srv/note").stdout.strip() == "hello","removing the service took its files along")


@scenario("a service stays on the server it's pinned to", many)
def pinned(bed):
    last = bed.workers[-1]
    bed.deploy(client("app", extra=f'on = "{last.hostname}"'))
    check(bed.where("app") == [last], f"it runs on {[s.name for s in bed.where('app')]}")
    first = bed.workers[0]
    bed.deploy(client("app", extra=f'on = "{first.hostname}"'))
    until("it to move", lambda: bed.where("app") == [first], 120)


@scenario("a service follows a zone and a label, and copies spread over zones", many)
def labels(bed):
    first, second = bed.workers[0], bed.workers[-1]
    def label(server, **labels):
        bed.main.api("PUT", f"/cluster/servers/{bed.id(server.name)}/labels", {"zone": labels.pop("zone", None), "labels": labels})
    shown = lambda server: next(s for s in bed.main.api("GET", "/cluster")["cluster"]["servers"] if s["id"] == bed.id(server.name))
    try:
        label(first, zone="a", ssd="true")
        label(second, zone="b")
        check(shown(first)["zone"] == "a" and shown(first)["labels"] == {"ssd": "true"}, f"the cluster shows {shown(first)}")
        check(shown(first)["arch"] in ("amd64", "arm64"), f"it doesn't know its processor: {shown(first)}")
        bed.deploy(client("app", extra="on = { ssd = true }"))
        check(bed.where("app") == [first], f"it runs on {[s.name for s in bed.where('app')]}")
        label(first, zone="a")
        label(second, zone="b", ssd="true")
        until("it to follow the label", lambda: bed.where("app") == [second], 120)
        bed.deploy(client("app", extra='on = { zone = ["a", "c"] }'))
        until("it to follow the zone", lambda: bed.where("app") == [first], 120)
        refused = bed.main.api("PUT", f"/cluster/servers/{bed.id(first.name)}/labels", {"labels": {"ssd": "a b"}}, want=400)
        check(refused["error"] == "invalid_labels", f"a label with a space was refused with {refused}")
    finally:
        for server in (first, second):
            label(server)


@scenario("emptying a server moves its services, their files and the database's writer", many)
def emptying(bed):
    database = '\n[databases.main]\nengine = "postgres"\nversion = "18"\ncopies = 2\n'
    files = lambda extra="": client("papers",extra=f'volumes = {{ data = "/data" }}\n{extra}')
    bed.deploy(database, seconds=600)
    settled(bed)
    first = bed.writer("main")
    here = f'on = "{first.hostname}"'
    rest = database + client("pinned", extra=here) + client("agent", copies='"every"')
    bed.deploy(rest + files(here))
    first.inside("papers", "echo kept > /data/note")
    bed.deploy(rest + files())
    check(bed.where("papers") == [first], "taking the pin off moved it")
    path = f"/cluster/servers/{bed.id(first.name)}/empty"
    via = next(s for s in bed.workers if s is not first)
    try:
        bed.main.api("PUT", path, {"empty": True})
        until("the files to move", lambda: (now := bed.where("papers")) and first not in now, 240)
        check(bed.where("papers")[0].inside("papers","cat /data/note") == "kept", "the service moved without its files")
        until("another server to take the writes", lambda: bed.writer("main", via) is not first, 180)
        until("another server to lead", lambda: bed.leader(via) != first.name, 120)
        stays = lambda: {s["service"]: s["moving"] for s in via.api("GET", path)["staying"]}
        until("only what can't move to stay", lambda: "papers" not in stays() and stays().get("pinned") is False, 120)
        check("agent" not in stays(), f"it lists {stays()}")
        bed.deploy(rest + files() + client("new", copies=2))
        check(first not in bed.where("new"), "a new service went to the server that's being emptied")
        check(first in bed.where("pinned") and first in bed.where("agent"), "it stopped something that should stay")
    finally:
        bed.main.api("PUT", path, {"empty": False})
    until("it to be used again", lambda: not bed.member(first.name)["empty"], 30)
    bed.deploy(rest + files() + client("later", copies=len(bed.workers)))
    until("it to get services again", lambda: first in bed.where("later"), 120)
    bed.deploy(client("app"), seconds=300)


@scenario("a full disk raises an alert and gets nothing new", many)
def full_disk(bed):
    first = bed.workers[0]
    key = f"cluster:disk:{bed.id(first.name)}"
    raised = lambda: next((a for a in bed.alerts() if a["key"] == key), None)
    names = ["fresh1", "fresh2", "fresh3"]
    try:
        first.sh(f"echo 1000000000 100000000000 > {DISK}")
        alert = until("the alert", raised, 200)
        check(alert["title"] == f"{first.hostname}'s disk is full", f"it says {alert}")
        until("the other servers to know", lambda: bed.member(first.name)["disk"] == {"free": 1000000000, "total": 100000000000}, 15)
        bed.deploy(client("app") + "".join(client(name) for name in names))
        for name in names:
            check(bed.where(name) and first not in bed.where(name), f"{name} went to the server with a full disk")
    finally:
        first.sh(f"rm -f {DISK}")
    until("the alert to resolve", lambda: not raised(), 200)
    bed.deploy(client("app"))


@scenario("old images go when the disk gets low, and other people's stay")
def old_images(bed):
    server = bed.workers[0]
    kept = "/var/lib/innos/images.json"
    source = lambda image, tag: client("app", image=image, extra=f'on = "{server.hostname}"\nenv = {{ TAG = "{tag}" }}')
    has = lambda image: server.sh(f"docker image inspect -f here {image}", check=False) == "here"
    bed.deploy(source("busybox:1.36", 1))
    old = server.sh("docker inspect -f '{{.Image}}' " + server.containers("app")[0])
    until("it to note the image", lambda: old in json.loads(server.sh(f"cat {kept}")), 150)
    server.sh("docker pull -q busybox:1.35")
    for tag in (2, 3):
        bed.deploy(source(BUSYBOX, tag))
    try:
        server.sh(f"echo 30000000000 1000000000000 > {DISK}")
        used = json.loads(server.sh(f"cat {kept}"))
        server.sh(f"cat > {kept}; kill -KILL $(cat /var/lib/innos/innos.pid)", stdin=json.dumps({**used, old: 1}))
        until("the old image to go", lambda: not has("busybox:1.36"), 200)
        check(has("busybox:1.35"), "it removed an image that no service used")
        check(has(BUSYBOX) and server.containers("app"), "it removed an image that's in use")
    finally:
        server.sh(f"rm -f {DISK}; docker image rm busybox:1.35", check=False)
    server.wait()
    bed.deploy(client("app"))


scenario.part("projects")


@scenario("one server runs more services than Docker has networks for")
def crowd_of_services(bed):
    server = bed.workers[0]
    names = [f"small{n}" for n in range(24)]
    small = "\n".join(client(name, extra=f'on = "{server.hostname}"') for name in names)
    bed.deploy(small + web("small", text="found", extra=f'on = "{server.hostname}"'), seconds=400)
    names.append("small")
    until("all of them to run", lambda: all(server.containers(name) for name in names), 60)
    ranges = server.sh("docker network ls -q | xargs docker network inspect -f '{{.Name}} {{range .IPAM.Config}}{{.Subnet}}{{end}}'").split("\n")
    own = [line for line in ranges if line.startswith(("innos-svc-small", "innos-small"))]
    check(len(own) == 2 * len(names), f"there are {len(own)} networks for {len(names)} services: {own}")
    check(all(line.endswith("/23") for line in own), f"Docker chose some of the addresses: {own}")
    ask(bed, "small0", "http://small.innos:8080", want="found")
    bed.deploy(client("app"), seconds=300)
    until("their networks to go", lambda: "small" not in server.sh("docker network ls --format '{{.Name}}'"), 120)


@scenario("projects deploy on their own and can't touch each other")
def projects(bed):
    main = bed.main
    bed.deploy(web("base"))
    made = main.api("POST", "/dev/tokens", {"name": "shop", "project": "shop"}, bed.token)
    token = made["secret"]
    main.api("PUT", "/dev/projects/shop", {"source": web("web", text="shop")}, token)
    until("the project to run", lambda: bed.where("shop-web"), 120)
    check(bed.where("base"), "deploying a project removed the cluster's service")
    main.api("PUT", "/dev/projects/other", {"source": web("x")}, token, want=403)
    main.api("PUT", "/dev/deploy", {"source": ""}, token, want=(401, 403))
    main.api("GET", "/people", token=token, want=(401, 403))
    bed.refused(web("base") + web("shop-web"))
    main.api("PUT", "/deploy/projects/shop/secrets/KEY", {"value": "s3cret"}, token)
    main.api("PUT", "/deploy/projects/other/secrets/KEY", {"value": "x"}, token, want=403)
    main.api("PUT", "/dev/projects/shop", {"source": client("web", extra='secrets = ["KEY"]')}, token)
    until("the project's secret to arrive", lambda: bed.where("shop-web")[0].inside("shop-web", "printenv KEY") == "s3cret", 120)
    bed.deploy(web("base", text="changed"))
    check(bed.where("shop-web"), "changing the cluster file removed a project")
    main.api("DELETE", "/dev/projects/shop", token=bed.token)
    until("the project to go", lambda: not bed.where("shop-web"), 120)
    check(bed.where("base"), "removing a project removed the cluster's service")
    main.api("DELETE", f"/dev/tokens/{made['token']['id']}", token=bed.token)
    main.api("GET", "/dev/projects/shop", token=token, want=401)


@scenario("two projects can both have an api, and each reaches its own")
def own_names(bed):
    main = bed.main
    put = lambda project, source, **more: main.api("PUT", f"/dev/projects/{project}", {"source": source, **more}, bed.token)
    allowed = 'reached_by = ["user", "shop/user"]'
    bed.deploy(web("api", text="cluster") + client("user"))
    shop = web("api", text="shop") + client("user") + '\n[environments.staging.services.api]\nenv = { STAGE = "staging" }\n'
    put("shop", shop)
    put("blog", web("api", text="blog", extra=allowed) + client("user"))
    put("shop-staging", shop.replace("echo shop", "echo staging"), environment="staging")
    put("other", client("user"))
    try:
        for user, want in (("user", "cluster"), ("shop-user", "shop"), ("blog-user", "blog"), ("shop-staging-user", "staging"), ("other-user", "cluster")):
            until(f"{user} to run", lambda: bed.where(user), 180)
            for host in ("api.innos", "api"):
                ask(bed, user, f"http://{host}:8080/", want=want)
        ask(bed, "shop-user", "http://api.blog.innos:8080/", want="blog")
        ask(bed, "user", "http://api.shop.innos:8080/", want="shop")
        said = bed.where("other-user")[0].inside("other-user", "wget -qO- -T 5 http://api.blog.innos:8080/ || echo refused", check=False)
        check(said.endswith("refused"), f"a service that isn't listed got {said}")
        put("other", web("api", text="later") + client("user"))
        ask(bed, "other-user", "http://api.innos:8080/", want="later", seconds=120)
        ask(bed, "user", "http://api.innos:8080/", want="cluster")
    finally:
        for project in ("blog", "shop", "shop-staging", "other"):
            main.api("DELETE", f"/dev/projects/{project}", token=bed.token)


@scenario("logs from every copy are kept, even after it's removed")
def logs(bed):
    copies = min(2, bed.layout.workers)
    talk = client("talk", copies=copies).replace('["sleep", "infinity"]', '["sh", "-c", "while true; do echo tick from $HOSTNAME; sleep 1; done"]')
    bed.deploy(talk)
    lines = lambda: bed.main.api("GET", "/deploy/services/talk/logs?tail=100", token=bed.token)
    until("logs from every copy", lambda: len({line["server_name"] for line in lines()}) == copies, 60)
    bed.deploy("")
    until("the service to go", lambda: not bed.where("talk"), 60)
    check(any("tick" in line["text"] for line in lines()), "the logs went with the container")


COLLECTOR = '''
import http.server, os, sys
class Take(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers["content-length"]))
        down = os.path.exists("/tmp/down") or self.headers["authorization"] != "Bearer hush"
        if not down:
            open("/tmp/got", "ab").write(body + b"\\n")
        self.send_response(503 if down else 200)
        self.send_header("content-length", "0")
        self.end_headers()
http.server.HTTPServer(("", 4318), Take).serve_forever()
'''


@scenario("new log lines are sent on, each once, also after an outage")
def sent_logs(bed):
    collector = bed.helper("collector", "python:3.13-alpine", "python", "-c", COLLECTOR)
    inside = lambda script: docker("exec", collector, "sh", "-c", script, check=False).stdout
    copies = min(2, bed.layout.workers)
    talk = client("talk", copies=copies).replace(
        '["sleep", "infinity"]', '["sh", "-c", "n=0; while true; do n=$((n+1)); echo line $HOSTNAME $n.; sleep 1; done"]')
    send = '\n[logs]\nkeep = "2d"\n[logs.send]\nurl = "http://collector:4318/v1/logs"\nheaders = { Authorization = "Bearer ${LOGS_TOKEN}" }\n'
    bed.main.api("POST", "/secrets/server", {"name": "LOGS_TOKEN", "value": "hush"})
    bed.deploy(send + talk)
    def lines():
        found = {}
        for host, number in re.findall(r"line (\w+) (\d+)\.", inside("cat /tmp/got 2>/dev/null")):
            found.setdefault(host, []).append(int(number))
        return found
    until("lines from every copy", lambda: len(lines()) == copies, 90)
    inside("touch /tmp/down")
    time.sleep(20)
    before = {host: max(numbers) for host, numbers in lines().items()}
    inside("rm /tmp/down")
    until("the lines from the outage", lambda: all(max(lines()[host]) > last + 15 for host, last in before.items()), 120)
    for host, numbers in lines().items():
        check(numbers == list(range(numbers[0], numbers[0] + len(numbers))), f"{host} sent {numbers}")


@scenario("inn os exec runs commands in a copy, wherever it is")
def exec_command(bed):
    main, last = bed.main, bed.workers[-1]
    bed.deploy(client("app", extra=f'on = "{last.hostname}"'))
    fingerprint = main.sh("inn os fingerprint")
    main.sh(f"inn os connect localhost --user {USER} --stdin --fingerprint '{fingerprint}'", stdin=PASSWORD)
    inn = "inn os exec app"
    check(main.sh(f"{inn} -- hostname") == last.inside("app", "hostname"), "it ran somewhere else")
    out = main.sh(f"{inn} -- sh -c 'cat; echo oops >&2; exit 7' 2>/tmp/err; echo \"code $?\"; cat /tmp/err", stdin="typed\n")
    check(out.split() == ["typed", "code", "7", "oops"], f"it printed {out}")
    count = main.sh(f"{inn} -- sh -c 'head -c 20000000 /dev/zero' | wc -c")
    check(count == "20000000", f"{count} bytes arrived")
    main.sh(f"timeout 5 {inn} -- sleep 4242 </dev/null", check=False)
    until("the command to end with its session", lambda: not last.inside("app", "pgrep -f 'sleep 424[2]'", check=False), 30)


@scenario("copies follow a number the service reports, and stay when it can't be read")
def reported(bed):
    metric = 'copies = { min = 1, max = 3, metric = { path = "/index.html", name = "queue_depth", target = 10, shared = true } }'
    grows = lambda depth: web(text=f"queue_depth {depth}", copies="@").replace("copies = @", metric)
    bed.deploy(grows(5) + client())
    count = lambda: sum(len(s.containers("web")) for s in bed.workers)
    time.sleep(90)
    check(count() == 1, f"{count()} copies run for a short queue")
    bed.deploy(grows(28) + client())
    until("three copies for a longer queue", lambda: count() == 3, 240)
    for server in bed.workers:
        for copy in server.containers("web"):
            server.sh(f"docker exec {copy} sh -c 'echo nothing here > /tmp/w/index.html'")
    time.sleep(90)
    check(count() == 3, f"{count()} copies are left after the number went missing")


@scenario("a copy that isn't ready gets no traffic and isn't restarted")
def unready(bed):
    server = bed.workers[0]
    here = f'on = "{server.hostname}"'
    ready = 'ready = { command = "test ! -e /tmp/busy", interval = "1s", retries = 1 }'
    bed.deploy(web(copies=2, extra=f"{ready}\n{here}") + client(extra=here))
    until("both copies to run", lambda: len(server.containers("web")) == 2, 120)
    paused = server.containers("web")[0]
    server.sh(f"docker exec {paused} sh -c 'echo paused > /tmp/w/index.html'")
    started = lambda: server.sh(f"docker inspect -f '{{{{.State.StartedAt}}}} {{{{.RestartCount}}}}' {paused}")
    before = started()
    asking = bed.where("client")[0]
    answers = lambda: {asking.inside("client", "wget -qO- -T 5 http://web.innos:8080") for _ in range(10)}
    until("both copies to answer", lambda: answers() == {"hello", "paused"}, 60)
    server.sh(f"docker exec {paused} touch /tmp/busy")
    until("the paused copy to stop answering", lambda: answers() == {"hello"}, 30)
    time.sleep(20)
    check(answers() == {"hello"}, "the paused copy got traffic again")
    check(started() == before, "the paused copy was restarted")
    server.sh(f"docker exec {paused} rm /tmp/busy")
    until("it to come back", lambda: answers() == {"hello", "paused"}, 30)
