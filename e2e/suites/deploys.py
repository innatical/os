"""Everything the deploy file promises for a cluster's own services."""

import time

from bed import PASSWORD, USER, Refused, check, until
from suites._shared import ask, client, suite, watch, web

LAYOUTS = ["single", "pair", "three"]
scenarios, scenario = suite()

many = lambda layout: layout.workers > 1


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


@scenario("a service stays on the server it's pinned to", many)
def pinned(bed):
    last = bed.workers[-1]
    bed.deploy(client("app", extra=f'on = "{last.hostname}"'))
    check(bed.where("app") == [last], f"it runs on {[s.name for s in bed.where('app')]}")
    first = bed.workers[0]
    bed.deploy(client("app", extra=f'on = "{first.hostname}"'))
    until("it to move", lambda: bed.where("app") == [first], 120)


@scenario("projects deploy on their own and can't touch each other")
def projects(bed):
    main = bed.main
    bed.deploy(web("base"))
    made = main.api("POST", "/dev/tokens", {"name": "shop", "project": "shop"}, bed.token)
    token = made["secret"]
    main.api("PUT", "/dev/projects/shop", {"source": web("shop-web", text="shop")}, token)
    until("the project to run", lambda: bed.where("shop-web"), 120)
    check(bed.where("base"), "deploying a project removed the cluster's service")
    main.api("PUT", "/dev/projects/other", {"source": web("x")}, token, want=403)
    main.api("PUT", "/dev/deploy", {"source": ""}, token, want=(401, 403))
    main.api("GET", "/people", token=token, want=(401, 403))
    clash = main.request("PUT", "/api/dev/projects/shop", {"source": web("base")}, token)
    check(400 <= clash.status < 500, f"a project took the cluster's service name: {clash}")
    main.api("PUT", "/deploy/projects/shop/secrets/KEY", {"value": "s3cret"}, token)
    main.api("PUT", "/deploy/projects/other/secrets/KEY", {"value": "x"}, token, want=403)
    main.api("PUT", "/dev/projects/shop", {"source": client("shop-web", extra='secrets = ["KEY"]')}, token)
    until("the project's secret to arrive", lambda: bed.where("shop-web")[0].inside("shop-web", "printenv KEY") == "s3cret", 120)
    bed.deploy(web("base", text="changed"))
    check(bed.where("shop-web"), "changing the cluster file removed a project")
    main.api("DELETE", "/dev/projects/shop", token=bed.token)
    until("the project to go", lambda: not bed.where("shop-web"), 120)
    check(bed.where("base"), "removing a project removed the cluster's service")
    main.api("DELETE", f"/dev/tokens/{made['token']['id']}", token=bed.token)
    main.api("GET", "/dev/projects/shop", token=token, want=401)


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
