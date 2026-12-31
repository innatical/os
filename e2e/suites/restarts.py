"""Servers that run innos under systemd, like real ones: restarting it, rebooting them and updating them together."""

import secrets

from bed import IMAGE, Stopped, check, docker, until
from suites._shared import POSTGRES, client, pause, settled, suite

LAYOUTS = ["pair", "three"]
STOP = True
scenarios, scenario = suite()

SYSTEMD = "innos-e2e-systemd"
ROUNDS = 2
MOVES_WITHIN = 20
PARTS = 700
FILES = {"talk": "caller", "sql": "notes", "lone": "notes"}

SOURCE = (
    '[databases.main]\nengine = "postgres"\ncopies = 2\n\n[databases.lone]\nengine = "postgres"\n'
    + client("notes", image=POSTGRES, extra='databases = ["main", "lone"]', copies='"every"')
    + client("caller", copies='"every"')
    + '\n[services.echo]\nimage = "busybox:1.37"\ncommand = ["nc", "-lk", "-p", "9000", "-e", "cat"]\nport = 9000\ninit = true\n'
)
TALK = "(n=0; while :; do n=$((n+1)); echo $n; sleep 0.1; done) | nc echo.innos 9000 > /tmp/talk$RUN; echo closed >> /tmp/talk$RUN"
SQL = ('(while :; do echo "insert into kept default values returning pg_backend_pid();"; sleep 0.2; done) '
       '| psql "$MAIN_URL" -qAtX > /tmp/sql$RUN 2>&1; echo closed >> /tmp/sql$RUN')
LONE = ('(while :; do echo "select pg_backend_pid();"; sleep 0.05; done) '
        '| psql "$LONE_URL" -qAtX > /tmp/lone$RUN 2>&1; echo closed >> /tmp/lone$RUN')
BULK = (f"head -c 1000000 /dev/urandom > /tmp/part; (for n in $(seq 1 {PARTS}); do cat /tmp/part; sleep 0.05; done) | tee /tmp/fifo "
        "| nc echo.innos 9000 | md5sum > /tmp/back; echo done >> /tmp/back")


def bed(layout):
    docker("build", "-q", "-t", SYSTEMD, "--build-arg", f"IMAGE={IMAGE}", "-f", "e2e/systemd.Dockerfile", "packaging")
    return {"image": SYSTEMD, "systemd": True}


def start(server, service, script, before=""):
    server.inside(service, f"{before}({script}) >/dev/null 2>&1 &", env={"RUN": server.bed.run})


def said(server, file):
    return server.inside(FILES[file], f"cat /tmp/{file}{server.bed.run}").split()


def talk(bed):
    bed.run = secrets.token_hex(4)
    for server in bed.workers:
        start(server, "caller", TALK)
        start(server, "notes", SQL)
        start(server, "notes", LONE)
    going(bed, dict.fromkeys(((s.name, file) for s in bed.workers for file in FILES), 5))


def lengths(bed):
    return {(server.name, file): len(said(server, file)) for server in bed.workers for file in FILES}


def going(bed, before):
    def more():
        now = lengths(bed)
        return all(now[key] > before[key] for key in before) or None
    until("every connection to carry something again", more, MOVES_WITHIN, every=0.5)


def unbroken(bed, after):
    for server in bed.workers:
        heard = said(server, "talk")
        check(heard == [str(n + 1) for n in range(len(heard))], f"{after}: a connection from {server.name} to a service ends in {heard[-3:]}")
        for file in ("sql", "lone"):
            sessions = said(server, file)
            check(len(set(sessions)) == 1, f"{after}: {server.name}'s session in the {file} database ends in {sessions[-8:]}")


@scenario("connections between services stay open while innos restarts on every server")
def restarts(bed):
    bed.deploy(SOURCE)
    settled(bed)
    for server in bed.workers:
        until(f"{server.name} to reach both databases",
              lambda: server.inside("notes", 'psql "$MAIN_URL" -Atc "select 1" && psql "$LONE_URL" -Atc "select 1"').split() == ["1", "1"], 90)
    bed.workers[0].inside("notes", 'psql "$MAIN_URL" -c "create table kept (n serial primary key)"')
    talk(bed)
    for server in bed.workers:
        start(server, "caller", BULK, before="mkfifo /tmp/fifo; (md5sum < /tmp/fifo) > /tmp/sent 2>/dev/null & ")
    pause(3)
    for turn in range(ROUNDS):
        for server in bed.servers.values():
            before, pid = lengths(bed), server.pid()
            with bed.timed(f"seconds until everything moves after restart {turn + 1} of {server.name}"):
                server.sh("systemctl restart innos")
                going(bed, before)
            check(server.pid() != pid, f"innos never restarted on {server.name}")
            unbroken(bed, f"restarting {server.name}")
            pause(3)
    for server in bed.workers:
        back = until("the long copy to end", lambda: (got := server.inside("caller", "cat /tmp/back").split()) and "done" in got and got, 240)
        sent = server.inside("caller", "cat /tmp/sent").split()
        check(back[0] == sent[0], f"{PARTS} MB from {server.name} came back different")


@scenario("a crash of innos restarts no service, and every app gets back to its database")
def crash(bed):
    before = {server.name: server.sh("docker ps -q --no-trunc | sort") for server in bed.workers}
    for server in bed.servers.values():
        pid = server.pid()
        server.sh("systemctl kill -s KILL innos")
        until(f"systemd to start innos on {server.name}", lambda: server.pid() not in ("", pid) and server.up(), 60)
    until("every server to be up", lambda: all(m["health"] == "up" for m in bed.members()), 120)
    check({s.name: s.sh("docker ps -q --no-trunc | sort") for s in bed.workers} == before, "a crash replaced containers")
    for server in bed.workers:
        until(f"{server.name} to reach its databases again",
              lambda: server.inside("notes", 'psql "$MAIN_URL" -Atc "select 1" && psql "$LONE_URL" -Atc "select 1"').split() == ["1", "1"], 60)


@scenario("after a reboot, what moved away stays stopped and the rest starts again")
def reboot(bed):
    home = bed.where("echo")[0]
    alive = next(s for s in bed.servers.values() if s is not home)
    for server in bed.workers:
        until(f"Docker to wait for innos after a reboot of {server.name}", lambda: " hold " in server.sh("systemctl cat docker"), 30)
    old = home.sh("docker ps -q --no-trunc --filter label=com.docker.compose.project=innos-echo")
    began = lambda: home.sh(f"docker inspect -f '{{{{.State.StartedAt}}}}' {old}", check=False)
    first = began()
    home.stop(kill=True)
    until("the service to run elsewhere", lambda: any(s.containers("echo") for s in bed.workers if s is not home), 240)
    until("the move to be finished", lambda: home.hostname not in [s["name"] for s in bed.item("echo", alive)["servers"]], 60)
    home.start()

    def gone():
        now = began()
        if now not in ("", first):
            raise Stopped(f"the copy that had moved away started again at {now}")
        return not now

    until("Docker to run", lambda: home.sh("docker version -f '{{.Server.Version}}'"), 60)
    until("the old copy to be removed", gone, 180)
    until("what stayed to run again", lambda: home.containers("notes") and home.containers("caller"), 120)
    until("every server to be up", lambda: all(m["health"] == "up" for m in bed.members()), 120)
    check(len(bed.where("echo")) == 1, "the service runs twice")
    settled(bed)
    talk(bed)
    unbroken(bed, "the reboot")


@scenario("every server is listed with its version, and all of them update together")
def together(bed):
    main = bed.main
    main.api("PUT", "/cluster/update/channel", {"channel": "beta"})
    view = lambda: main.api("GET", "/cluster/update")
    seen = main.api("GET", "/cluster/update?check=true")
    check(not seen["unreachable"], "the list of releases can't be reached")
    check(sorted(s["name"] for s in seen["servers"]) == sorted(s.hostname for s in bed.servers.values()), f"it lists {seen['servers']}")
    check([s["name"] for s in seen["servers"] if s["witness"]] == (["innos-witness"] if bed.layout.witness else []), "the wrong servers are witnesses")
    check(seen["supported"] and {s["version"] for s in seen["servers"]} == {seen["version"]}, f"the versions are {seen['servers']}")
    main.api("POST", "/cluster/update", {"version": "1.0.0"}, want=400)
    version = seen["available"]
    if not version:
        bed.measure("updated to", "nothing, because no newer release is published")
        return
    before = {server.name: server.sh("docker ps -q --no-trunc | sort") for server in bed.workers}
    main.api("POST", "/cluster/update", {"version": version})

    def over():
        update = view()["update"]
        if update["problem"]:
            raise Stopped(f"the update stopped: {update['problem']}")
        return update["finished"]

    with bed.timed("seconds to update every server"):
        until("every server to be updated", over, 1200, every=3)
    versions = {s["name"]: s["version"] for s in view()["servers"]}
    check(set(versions.values()) == {version}, f"after updating to {version} they run {versions}")
    bed.measure("updated to", version)
    check({s.name: s.sh("docker ps -q --no-trunc | sort") for s in bed.workers} == before, "the update replaced containers")
    unbroken(bed, "updating every server")
