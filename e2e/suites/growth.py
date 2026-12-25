"""Clusters that change size: joining, leaving, removing, replacing and recovering."""

from bed import PASSWORD, check, until
from suites._shared import ask, client, pause, suite, web

LAYOUTS = ["single", "two", "pair"]
STOP = True
scenarios, scenario = suite()

one = lambda layout: layout.name == "single"
two = lambda layout: layout.name == "two"
pair = lambda layout: layout.name == "pair"


def code(server):
    return until("a setup code", lambda: server.sh("inn os setup-code 2>/dev/null || innos setup-code").split()[-1], 30)


def running(server):
    """A server that never started would be kept out too."""
    check(server.sh("kill -0 $(cat /var/lib/innos/innos.pid) && echo up", check=False) == "up", f"innos isn't running on {server.name}")


@scenario("a server with the wrong secret or a bad token is kept out")
def strangers(bed):
    bed.deploy(web() + client())
    config = bed.config("stranger")
    config["cluster"] = {"secret": "f" * 48, "join": f"innos-{bed.first}:8091"}
    stranger = bed.add("stranger", config)
    pause(15)
    running(stranger)
    check(all(m["name"] != "innos-stranger" for m in bed.members()), "a server with the wrong secret got in")
    token = bed.main.api("GET", "/cluster/token")["token"]
    bad = token[:-6] + ("aaaaaa" if token[-6:] != "aaaaaa" else "bbbbbb")
    reply = stranger.http("POST", "/api/setup/cluster/join", {"token": bad}, code(stranger))
    check(reply.status >= 400, f"a bad token was taken: {reply}")
    bed.destroy("stranger")


def hungry(bed, copies):
    memory = int(bed.main.sh("awk '/MemTotal/ {print $2}' /proc/meminfo")) * 1024
    return web() + client() + client("hungry", copies=copies, extra=f'needs = {{ memory = "{memory * 55 // 100}b" }}')


@scenario("a copy that doesn't fit waits and says why")
def no_room(bed):
    before = len(bed.workers)
    bed.deploy(hungry(bed, before + 1), wait=False)
    until("a copy on each server", lambda: len(bed.where("hungry")) == before, 180)
    note = until("the plan to say why", lambda: next((n["text"] for n in bed.view()["plan"]["notes"] if n["service"] == "hungry"), None), 60)
    check("waiting for room" in note and "of memory" in note, f"the plan says {note!r}")
    check(all(len(s.containers("hungry")) == 1 for s in bed.workers), "a server got more than it can hold")


@scenario("a server joins with a token from Settings, and gets a copy of what runs everywhere")
def token(bed):
    bed.deploy(hungry(bed, len(bed.workers) + 1) + client("agent", copies='"every"'), wait=False)
    until("an agent on every server", lambda: all(len(s.containers("agent")) == 1 for s in bed.workers), 120)
    server = bed.add("extra", {"cluster_advertise": "innos-extra:8091"})
    server.wait_http()
    made = bed.main.api("GET", "/cluster/token")["token"]
    reply = server.http("POST", "/api/setup/cluster/join", {"token": made}, code(server))
    check(reply.status == 204, f"joining answered {reply}")
    bed.settle(len(bed.servers))
    server.wait()
    server.api("GET", "/servers")
    ask(bed, "client", "http://web.innos:8080/", want="hello")
    until("the copy that waited to start there", lambda: server.containers("hungry"), 180)
    until("an agent there too", lambda: server.containers("agent"), 60)


@scenario("a server is added from the cluster with its address and code")
def address(bed):
    server = bed.add("fourth", {"cluster_advertise": "innos-fourth:8091"})
    server.wait_http()
    setup = code(server)
    wrong = bed.main.request("POST", "/api/cluster/servers", {"address": "innos-fourth:8090", "code": "AAAA-BBBB"}, bed.admin)
    check(400 <= wrong.status < 500, f"a wrong code was taken: {wrong}")
    bed.main.api("POST", "/cluster/servers", {"address": "innos-fourth:8090", "code": setup})
    bed.settle(len(bed.servers))


@scenario("services move to new servers when asked for more copies")
def spread(bed):
    bed.deploy(web(copies=len(bed.workers)) + client())
    check(len(bed.where("web")) == len(bed.workers), "a new server got no copy")


@scenario("a server becomes a witness and stops running things")
def becomes_witness(bed):
    full = len(bed.workers)
    bed.deploy(web(copies=full - 1) + client())
    server = next(s for s in bed.where("web") if s.name not in (bed.first, bed.leader()))
    bed.main.api("PUT", f"/cluster/servers/{bed.id(server.name)}/witness", {"witness": True})
    until("its services to move off", lambda: not server.containers("web") and len(bed.where("web")) == full - 1, 180)
    bed.main.api("PUT", f"/cluster/servers/{bed.id(server.name)}/witness", {"witness": False})
    bed.deploy(web(copies=full) + client())
    check(server.containers("web"), "it doesn't run services again")


@scenario("a server leaves, and what it ran runs elsewhere")
def leaves(bed):
    server = bed.fourth
    server.api("POST", "/cluster/leave")
    del bed.servers["fourth"]
    bed.settle(len(bed.servers))
    check(server.request("PUT", "/api/dev/deploy", {"source": ""}, bed.token).status >= 400, "it still acts for the cluster")
    ask(bed, "client", "http://web.innos:8080/", want="hello", seconds=90)
    bed.servers["fourth"] = server
    bed.destroy("fourth")


@scenario("a removed server is out for good, and its secret no longer opens the door")
def removed(bed):
    server = bed.extra
    server.admin()
    server.stop(kill=True)
    until("it to show as down", lambda: bed.member("extra")["health"] == "down", 60)
    bed.main.api("DELETE", f"/cluster/servers/{bed.id('extra')}")
    del bed.servers["extra"]
    bed.settle(len(bed.servers))
    server.start()
    pause(10)
    check(all(m["name"] != "innos-extra" for m in bed.members()), "it came back in on its own")
    bed.servers["extra"] = server
    bed.destroy("extra")
    again = bed.add("again")
    pause(20)
    running(again)
    check(all(m["name"] != "innos-again" for m in bed.members()), "the old secret still lets servers in")
    bed.destroy("again")


@scenario("the last server can't be removed from itself")
def self_removal(bed):
    reply = bed.main.request("DELETE", f"/api/cluster/servers/{bed.id(bed.first)}", token=bed.admin)
    check(400 <= reply.status < 500, f"removing itself answered {reply}")


@scenario("a dead server is replaced by a new one with the same name", pair)
def replaced(bed):
    bed.two.stop(kill=True)
    until("it to show as down", lambda: bed.member("two")["health"] == "down", 60)
    bed.main.api("DELETE", f"/cluster/servers/{bed.id('two')}")
    bed.destroy("two")
    server = bed.add("two", {"cluster_advertise": "innos-two:8091"})
    server.wait_http()
    reply = server.http("POST", "/api/setup/cluster/join", {"token": bed.main.api("GET", "/cluster/token")["token"]}, code(server))
    check(reply.status == 204, f"joining answered {reply}")
    bed.settle(3)
    bed.deploy(web(copies=2, text="again") + client())
    ask(bed, "client", "http://web.innos:8080/", want="again")
