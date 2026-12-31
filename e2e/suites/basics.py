"""What has to work on every layout, from one server to five."""

from bed import PASSWORD, USER, check, until
from suites._shared import ask, client, suite, web

LAYOUTS = ["standalone", "single", "two", "pair", "pair-late", "three", "three-witness", "five"]
scenarios, scenario = suite()

clustered = lambda layout: layout.cluster
alone = lambda layout: not layout.cluster


@scenario("the owner signs in and strangers don't")
def accounts(bed):
    main = bed.main
    main.api("POST", "/login", {"username": USER, "password": PASSWORD})
    main.api("POST", "/login", {"username": USER, "password": "wrong-password"}, want=401)
    again = main.request("POST", "/api/setup", {"code": bed.setup_code, "username": "eve", "password": PASSWORD})
    check(400 <= again.status < 500, f"a second setup answered {again}")
    for path in ("/servers", "/people", "/backups", "/backups/offsite", "/alerts", "/services", "/dev/deploy"):
        reply = main.request("GET", f"/api{path}")
        check(reply.status == 401, f"{path} answered a stranger {reply}")
    main.api("GET", "/dev/check", token=bed.token)
    main.api("GET", "/dev/check", token="innd_" + "x" * 40, want=401)


@scenario("every server takes the same sign-in", clustered)
def shared_accounts(bed):
    for server in bed.servers.values():
        check(len(server.api("GET", "/cluster")["cluster"]["servers"]) == len(bed.servers), f"{server.name} sees another cluster")


@scenario("the leader and the witness are where they should be", clustered)
def roles(bed):
    members = bed.members()
    check(sum(m["leader"] for m in members) == 1, f"not one leader: {members}")
    check([m["name"] for m in members if m["witness"]] == (["innos-witness"] if bed.layout.witness else []), f"wrong witnesses: {members}")
    if bed.layout.witness:
        until("the witness to hand leadership over", lambda: bed.leader() != "witness", 90)


@scenario("deploying without a cluster says so", alone)
def no_cluster(bed):
    reply = bed.main.request("PUT", "/api/dev/deploy", {"source": web()}, bed.token)
    check(reply.status == 404 and "no_cluster" in reply.text, f"answered {reply}")
    check(bed.main.api("GET", "/cluster")["cluster"] is None, "a standalone server is in a cluster")


@scenario("a standalone server imports, backs up, restores and removes a service", alone)
def standalone_service(bed):
    main = bed.main
    main.sh("""mkdir -p /srv/notes && cat > /srv/notes/compose.yaml <<'YAML'
services:
  notes:
    image: busybox:1.37
    init: true
    command: ["sh", "-c", "exec httpd -f -p 8080 -h /data"]
    ports: ["8085:8080"]
    volumes: ["data:/data", "./files:/files", "./app.conf:/app.conf", "/srv/media:/media"]
volumes:
  data:
YAML
mkdir -p /srv/media /srv/notes/files && echo first > /srv/notes/files/x && echo first > /srv/notes/app.conf && echo first > /srv/media/x
cd /srv/notes && docker compose up -d && docker compose exec -T notes sh -c 'echo first > /data/index.html'""")
    found = main.api("GET", "/found")["found"]
    check([f["project"] for f in found] == ["notes"], f"found {found}")
    main.api("POST", "/found/notes/import", {"name": "notes"})
    until("the imported service to run", lambda: main.containers("notes"), 60)
    read = lambda: main.inside("notes", "cat /data/index.html")
    check(read() == "first", "importing lost the data")
    main.api("POST", "/services/notes/backups")
    saved = main.api("GET", "/backups")
    main.inside("notes", "echo second > /data/index.html; echo second > /files/x; echo new > /files/new; echo second > /app.conf; echo second > /media/x")
    id = next(b["id"] for b in saved if b["service"] == "notes")
    main.api("POST", f"/services/notes/backups/{id}/restore")
    until("the backup to be back", lambda: read() == "first", 60)
    look = main.inside("notes", "cat /files/x /app.conf /media/x; ls /files")
    check(look.split() == ["first", "first", "second", "x"], f"its folders hold {look}")
    main.api("POST", "/services/notes/stop")
    until("the service to stop", lambda: not main.containers("notes"), 60)
    main.api("POST", "/services/notes/start")
    until("the service to start", lambda: main.containers("notes"), 60)
    main.api("DELETE", "/services/notes", {"delete_volumes": True})
    until("the service to go", lambda: not main.containers("notes", all=True), 60)
    check("notes_data" not in main.sh("docker volume ls -q"), "deleting its data left the volume")
    check(main.sh("cat /srv/media/x /srv/notes/files/x").split() == ["second", "first"], "deleting the service touched the server's own folders")


@scenario("a service runs its copies on separate servers, never on the witness", clustered)
def copies(bed):
    want = min(3, bed.layout.workers)
    bed.deploy(web(copies=want) + client())
    check(len(bed.where("web")) == want, f"web runs on {[s.name for s in bed.where('web')]}, wanted {want} servers")
    if bed.layout.witness:
        check(not bed.witness.containers("web", all=True), "the witness runs a service")
    ask(bed, "client", "http://web.innos:8080/", want="hello")


@scenario("a renamed server is called that everywhere, and keeps running its services", clustered)
def renamed(bed):
    server = bed.workers[-1]
    names = lambda via: sorted(m["name"] for m in bed.members(via))
    before, old = server.sh("docker ps -q --no-trunc | sort"), names(bed.main)
    server.sh("hostname innos-renamed")
    new = sorted("innos-renamed" if name == server.hostname else name for name in old)
    for one in bed.servers.values():
        until(f"{one.name} to see the new name", lambda: names(one) == new, 90)
    check(server.sh("docker ps -q --no-trunc | sort") == before, "the new name replaced its containers")
    server.sh(f"hostname {server.hostname}")
    until("the old name to be back", lambda: names(bed.main) == old, 90)


@scenario("servers and the control panel ask to join a tailnet, and leave nothing when it's turned off",
          lambda layout: layout.name in ("standalone", "pair"))
def tailnet(bed):
    main = bed.main
    theirs = lambda server: server.sh("docker ps -a --format '{{.Names}}' | grep -E '^innos-(tailscale|tailnet-)' | sort", check=False).split()
    asks = lambda url: (url or "").startswith("https://login.tailscale.com/")
    main.api("POST", "/tailscale/connect", {}, timeout=300)
    for server in bed.servers.values():
        until(f"{server.name} to ask for a sign-in", lambda: asks(server.api("GET", "/tailscale")["login_url"]), 180)
    ran = main.sh("timeout 25 docker events --filter container=innos-tailscale --format '{{.Action}}'", check=False)
    check("tailscale status" not in ran, f"it starts a program for every look at Tailscale: {ran}")
    check(main.api("GET", "/tailscale")["phase"] == "needs_login", f"Tailscale is {main.api('GET', '/tailscale')}")
    if bed.layout.cluster:
        main.api("PUT", "/tailscale/panel", {}, timeout=300)
        holders = lambda: [s.name for s in bed.servers.values() if "innos-tailnet-control_panel" in theirs(s)]
        until("the shared name to ask for a sign-in", lambda: asks((main.api("GET", "/tailscale")["panel"] or {}).get("login_url")), 180)
        until("only the leader to hold the shared name", lambda: holders() == [bed.leader()], 60)
        main.api("DELETE", "/tailscale/panel")
        until("the shared name to go", lambda: not holders(), 90)
    main.api("POST", "/tailscale/disconnect")
    until("Tailscale to be gone", lambda: not any(theirs(s) for s in bed.servers.values()), 120)


@scenario("more copies than there are servers share them evenly", clustered)
def too_many(bed):
    copies = bed.layout.workers + 1
    bed.deploy(web(text="crowded", copies=copies) + client())
    spread = lambda: sorted(len(s.containers("web")) for s in bed.workers)
    until("the copies to share the servers", lambda: spread() == [1] * (bed.layout.workers - 1) + [2], 180)
    ask(bed, "client", "http://web.innos:8080/", want="crowded")


@scenario("killing every server at once loses nothing", clustered)
def power_cut(bed):
    volume = client("keeper", extra='volumes = { data = "/data" }')
    bed.deploy(web(copies=min(2, bed.layout.workers)) + client() + volume)
    home = bed.where("keeper")[0]
    home.inside("keeper", "echo precious > /data/file && sync")
    before = bed.view()["history"][0]["id"]
    for server in bed.servers.values():
        server.stop(kill=True)
    for server in bed.servers.values():
        server.start()
    until("every server to be up again", lambda: all(m["health"] == "up" for m in bed.members()), 120)
    ask(bed, "client", "http://web.innos:8080/", want="hello", seconds=120)
    until("the volume to be back", lambda: home.inside("keeper", "cat /data/file") == "precious", 90)
    check(bed.view()["history"][0]["id"] == before, "the history changed")
    check(len(bed.where("keeper")) == 1, "the service with a volume runs twice")
    bed.main.api("GET", "/dev/check", token=bed.token)


@scenario("a standalone server keeps everything when it is killed", alone)
def standalone_power_cut(bed):
    bed.main.stop(kill=True)
    bed.main.start()
    bed.main.api("GET", "/servers")
    bed.main.api("GET", "/dev/check", token=bed.token)


@scenario("removing everything leaves nothing running", clustered)
def empty(bed):
    bed.deploy("")
    until("every container to go", lambda: not any(s.containers(n, all=True) for s in bed.workers for n in ("web", "client", "keeper")), 60)
