"""Losing servers on every layout. What survives follows from how many voters are left."""

from bed import check, until
from suites._shared import ask, client, pause, suite, web

LAYOUTS = ["two", "pair", "pair-late", "three", "three-witness", "five"]
scenarios, scenario = suite()


def source(bed):
    return web(copies=min(2, bed.layout.workers)) + "".join(client(f"client-{s.name}", extra=f'on = "{s.hostname}"') for s in bed.workers)


def lose(bed, name, kill=True):
    """Takes a server away and checks the rest behave as their voters allow."""
    voters = bed.voters()
    gone = bed.servers[name]
    others = [s for s in bed.servers.values() if s is not gone]
    for server in others:
        server.admin()
    left = [v for v in voters if v != name]
    keeps = len(left) * 2 > len(voters)
    gone.stop(kill=kill)
    alive = next(s for s in others if s.name != "witness")
    if keeps:
        until("the rest to agree on a leader", lambda: bed.leader(alive) != name, 60)
        until("the lost server to show as down", lambda: bed.member(name, alive)["health"] == "down", 60)
        check(alive.request("GET", "/api/dev/check", token=bed.token).status == 204, "the token stopped working")
    else:
        pause(15)
        reply = alive.request("PUT", "/api/dev/deploy", {"source": ""}, bed.token, timeout=60)
        check(reply.status >= 500, f"a deploy was taken without a majority: {reply}")
    watcher = next(s for s in bed.workers if s is not gone)
    other_copy = any(s.containers("web") for s in others)
    if other_copy:
        until("the service to answer from a server that's left",
              lambda: "hello" in watcher.inside(f"client-{watcher.name}", "wget -qO- -T 5 http://web.innos:8080/"), 60)
    return alive, keeps


def back(bed, name):
    bed.servers[name].start()
    until("every server to be up again", lambda: all(m["health"] == "up" for m in bed.members()) and any(m["leader"] for m in bed.members()), 120)
    until("the voters to settle", lambda: len(bed.voters()) == bed.layout.voters, 120)


@scenario("services are spread out to begin with")
def begin(bed):
    bed.deploy(source(bed))
    if bed.layout.witness:
        until("the witness to hand leadership over", lambda: bed.leader() != "witness", 90)


@scenario("the leader is killed")
def leader(bed):
    name = bed.leader()
    lose(bed, name)
    back(bed, name)
    ask(bed, f"client-{bed.workers[0].name}", "http://web.innos:8080/", want="hello")


@scenario("a server that isn't the leader is shut down")
def follower(bed):
    name = next(s.name for s in bed.workers if s.name != bed.leader())
    lose(bed, name, kill=False)
    back(bed, name)


@scenario("the witness is killed", lambda layout: layout.witness)
def witness(bed):
    alive, keeps = lose(bed, "witness")
    check(keeps, "losing the witness lost the majority")
    release = bed.deploy(source(bed) + client("late"), via=alive)
    check(release["status"] == "done", f"deploying without the witness: {release}")
    back(bed, "witness")


@scenario("a copy moves off a lost server", lambda layout: layout.fails_over)
def heal(bed):
    bed.deploy(web("lonely", copies=1) + source(bed))
    home = bed.where("lonely")[0]
    alive, _ = lose(bed, home.name)
    until("a new copy on another server", lambda: any(s.containers("lonely") for s in bed.workers if s is not home), 180)
    until("the move to be finished", lambda: home.hostname not in [s["name"] for s in bed.item("lonely", alive)["servers"]], 60)
    back(bed, home.name)
    until("only one copy to be left", lambda: len(bed.where("lonely")) == 1, 120)
    until("the old copy to be gone", lambda: not home.containers("lonely", all=True), 120)
    check(home.started("lonely") == 0, "the copy that had moved away started again")
    until("what stayed to run again", lambda: home.containers(f"client-{home.name}"), 60)
    policies = home.sh("docker inspect -f '{{.HostConfig.RestartPolicy.Name}}' " + " ".join(home.containers(f"client-{home.name}")))
    check(set(policies.split()) == {"unless-stopped"}, f"Docker won't restart it after a crash: {policies}")


@scenario("a server cut off from the network rejoins", lambda layout: layout.fails_over)
def partition(bed):
    victim = next(s for s in bed.workers if s.name != bed.leader())
    victim.cut()
    alive = next(s for s in bed.workers if s is not victim)
    until("it to show as down", lambda: bed.member(victim.name, alive)["health"] == "down", 60)
    pause(10)
    victim.join()
    victim.find_port()
    until("it to be up again", lambda: bed.member(victim.name, alive)["health"] == "up", 90)


@scenario("a server that comes back alone waits a minute for the other, then starts its services", lambda layout: layout.name == "two")
def alone(bed):
    server = next(s for s in bed.workers if s.name not in bed.voters())
    other = next(s for s in bed.workers if s is not server)
    for one in (server, other):
        one.stop(kill=True)
    server.start()
    pause(20)
    check(server.started("web") == 0, "it started before the cluster could confirm it")
    until("its services to run", lambda: server.containers("web"), 90)
    back(bed, other.name)
    ask(bed, f"client-{server.name}", "http://web.innos:8080/", want="hello")


@scenario("only innos crashes, and running services don't notice")
def crash(bed):
    server = bed.where("web")[0]
    started = lambda: server.sh("docker inspect -f '{{.State.StartedAt}}' $(docker ps -q --filter label=com.docker.compose.project=innos-web)")
    before = started()
    server.restart_innos()
    pause(2)
    server.wait()
    until("every server to be up again", lambda: all(m["health"] == "up" for m in bed.members()), 90)
    check(started() == before, "a service restarted with innos")
    ask(bed, f"client-{server.name}", "http://web.innos:8080/", want="hello")


@scenario("two of five servers are lost at once", lambda layout: len(layout.servers) == 5)
def two_of_five(bed):
    names = [n for n in bed.voters() if n != bed.leader()][:2]
    for name in names:
        bed.servers[name].stop(kill=True)
    alive = next(s for s in bed.workers if s.name not in names)
    release = bed.deploy(web("late", copies=3), via=alive)
    check(release["status"] == "done", f"three of five couldn't deploy: {release}")
    for name in names:
        bed.servers[name].start()
    until("every server to be up again", lambda: all(m["health"] == "up" for m in bed.members()), 120)


@scenario("most servers are lost, and forcing recovery brings the rest back", lambda layout: layout.voters == 3)
def majority(bed):
    keep = next(s for s in bed.workers)
    keep.admin()
    lost = [s for s in bed.servers.values() if s is not keep]
    for server in lost:
        server.stop(kill=True)
    until("deploys to stop being taken", lambda: keep.request("PUT", "/api/dev/deploy", {"source": ""}, bed.token, timeout=30).status >= 500, 90)
    recovered = lambda: keep.request("POST", "/api/cluster/recover", {"force": False}, keep.admin()).status in (200, 204)
    until("the others to count as gone, so it can recover", recovered, 60)
    until("the server to lead on its own", lambda: bed.leader(keep) == keep.name, 60)
    release = bed.deploy(web("after"), via=keep)
    check(release["status"] == "done", f"it can't deploy on its own: {release}")
