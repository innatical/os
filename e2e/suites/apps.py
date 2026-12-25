"""What services and projects can ask for: sleeping, limits, priorities, secret files, previews and port forwarding."""

import time

from bed import PASSWORD, USER, check, until
from suites._shared import POSTGRES, ask, client, suite, web

LAYOUTS = ["single", "pair"]
scenarios, scenario = suite()


def signed_in(server):
    """Connects the command line on a server to itself."""
    fingerprint = server.sh("inn os fingerprint")
    server.sh(f"inn os connect localhost --user {USER} --stdin --fingerprint '{fingerprint}'", stdin=PASSWORD)


def count(bed, service):
    return sum(len(server.containers(service)) for server in bed.workers)


@scenario("a service nobody uses goes to sleep, and the next request wakes it")
def sleeping(bed):
    asleep = web(copies='{ min = 0, max = 3, idle = "1m" }', extra="background = true")
    bed.deploy(asleep + client())
    ask(bed, "client", "http://web.innos:8080/", want="hello")
    began = time.monotonic()
    while time.monotonic() - began < 100:
        ask(bed, "client", "http://web.innos:8080/", want="hello", seconds=5)
        check(count(bed, "web") > 0, "it slept while something used it")
        time.sleep(5)
    until("it to fall asleep", lambda: count(bed, "web") == 0, 180)
    check(bed.item("web")["copies"] == 0, f"it's listed as {bed.item('web')['copies']} copies")
    many = "for i in 1 2 3 4 5; do wget -qO- -T 90 http://web.innos:8080/ & done; wait"
    with bed.timed("waking a service", within=45):
        said = bed.where("client")[0].inside("client", many, timeout=120)
    check(said.split() == ["hello"] * 5, f"the requests that woke it got {said}")
    until("it to fall asleep again", lambda: count(bed, "web") == 0, 240)
    bed.deploy(asleep.replace("echo hello", "echo changed") + client())
    ask(bed, "client", "http://web.innos:8080/", want="changed", seconds=120)


@scenario("a project can't go over its limits")
def limited(bed):
    main = bed.main
    bed.deploy('[projects.shop]\nmost = { copies = 2, memory = "128m" }\n')
    put = lambda source, **more: main.api("PUT", "/dev/projects/shop", {"source": source}, bed.token, **more)
    sized = lambda copies, memory: client("app", copies=copies, extra=f'memory = "{memory}"')
    try:
        for source, word in ((sized(3, "32m"), "copies"), (sized(2, "100m"), "memory"), (client("app"), "memory")):
            said = str(put(source, want=(400, 422)))
            check(word in said, f"the refusal says {said}")
        put(sized(2, "64m"))
        until("what fits to run", lambda: count(bed, "shop-app") == 2, 180)
    finally:
        main.api("DELETE", "/dev/projects/shop", token=bed.token)


@scenario("a service with a high priority gets the room of one with a low priority")
def priorities(bed):
    server = bed.workers[0]
    megabytes = int(server.sh("awk '/MemTotal/ {print $2}' /proc/meminfo")) // 1024
    most = f'needs = {{ memory = "{megabytes // 2}m" }}\non = "{server.hostname}"\n'
    low = client("later", extra=most + 'priority = "low"')
    bed.deploy(low)
    until("the low one to run", lambda: count(bed, "later") == 1, 120)
    bed.deploy(low + client("first", extra=most + 'priority = "high"'), wait=False)
    until("the high one to take its room", lambda: count(bed, "first") == 1 and count(bed, "later") == 0, 180)
    bed.deploy(low)
    until("the low one to come back", lambda: count(bed, "later") == 1, 180)


@scenario("a secret can be a file, and changes without a new container")
def secret_files(bed):
    give = lambda value: bed.main.api("PUT", "/deploy/services/app/secrets/TLS_KEY", {"value": value}, bed.token)
    give("first-key")
    trap = 'command = ["sh", "-c", "trap \'echo again >> /tmp/told\' HUP; while true; do sleep 1; done"]'
    source = client("app", extra='secrets = [{ name = "TLS_KEY", file = "/run/secrets/tls.key" }]\nreload = "HUP"')
    bed.deploy(source.replace('command = ["sleep", "infinity"]', trap))
    server = bed.where("app")[0]
    read = lambda: server.inside("app", "cat /run/secrets/tls.key", check=False)
    until("the file", lambda: read() == "first-key", 60)
    container = server.containers("app")[0]
    check("first-key" not in server.sh(f"docker inspect {container}"), "the secret is in the container's settings")
    check(not server.sh("grep -rl first-key /var/lib/innos/services", check=False), "the secret is on the disk")
    check(server.inside("app", "echo x > /run/secrets/tls.key 2>/dev/null && echo wrote || echo refused") == "refused", "the service can change it")
    give("second-key")
    until("the new secret", lambda: read() == "second-key", 90)
    until("the signal", lambda: "again" in server.inside("app", "cat /tmp/told", check=False), 30)
    check(server.containers("app") == [container], "the container was replaced")
    server.stop()
    server.start()
    until("the file after a restart", lambda: read() == "second-key", 180)


@scenario("a service and a database can be opened on someone's computer")
def forwarded(bed):
    main, last = bed.main, bed.workers[-1]
    database = f'\n[databases.main]\nengine = "postgres"\nversion = "18"\n'
    bed.deploy(web("inner", text="reached", extra=f'background = true\non = "{last.hostname}"') + database + client(image=POSTGRES, extra='databases = { main = "shop" }'))
    signed_in(main)
    main.sh("(inn os forward inner 18080:8080 > /tmp/forward 2>&1 & echo $! > /tmp/forward.pid); (inn os forward main 15432:5432 > /tmp/forward-main 2>&1 & echo $! > /tmp/forward-main.pid)")
    try:
        got = lambda: main.sh("wget -qO- -T 10 -t 1 http://127.0.0.1:18080/", check=False)
        until("the service through the port", lambda: got() == "reached", 60)
        check(main.sh("for i in $(seq 20); do wget -qO- -t 1 http://127.0.0.1:18080/ & done; wait").split() == ["reached"] * 20, "some connections were lost")
        ssl = r"exec 3<>/dev/tcp/127.0.0.1/15432; printf '\0\0\0\010\004\322\026\057' >&3; timeout 10 head -c 1 <&3"
        until("the database to offer encryption", lambda: main.sh(f'bash -c "{ssl}"', check=False) == "S", 60)
        audit = str(main.api("GET", "/audit"))
        check("Forwarded a port" in audit, "the audit log doesn't have it")
    finally:
        main.sh("kill $(cat /tmp/forward.pid /tmp/forward-main.pid)", check=False)
    until("the port to close", lambda: main.sh("wget -qO- -T 2 -t 1 http://127.0.0.1:18080/ 2>/dev/null || echo closed", check=False) == "closed", 20)


@scenario("a preview is a small copy of a project that leaves nothing behind")
def previews(bed):
    main = bed.main
    bed.deploy('[previews]\nprojects = ["shop"]\ncount = 1\n')
    source = web(copies=2, extra="volumes = {}") + client("store", extra='volumes = { data = "/data" }') + """
[environments.preview]
each = "pull_request"
[environments.preview.services.store.env]
PULL = "number {number}"
"""
    put = lambda number, **more: main.api("PUT", f"/dev/projects/shop-preview-{number}", {"source": source, "environment": f"preview-{number}"}, bed.token, **more)
    put(7)
    try:
        until("the preview to run", lambda: bed.where("shop-preview-7-store") and bed.where("shop-preview-7-web"), 180)
        check(count(bed, "shop-preview-7-web") == 1, "it has more than one copy")
        server = bed.where("shop-preview-7-store")[0]
        check(server.inside("shop-preview-7-store", "echo kept > /data/x; echo $PULL") == "number 7", "it doesn't know its number")
        volumes = lambda: server.sh("docker volume ls -q")
        check("shop-preview-7-store" in volumes(), f"its volume is missing from {volumes()}")
        said = str(put(8, want=(400, 422)))
        check("previews already" in said, f"a second one was answered {said}")
        main.api("PUT", "/dev/projects/blog-preview-7", {"source": source, "environment": "preview-7"}, bed.token, want=(400, 422))
    finally:
        main.api("DELETE", "/dev/projects/shop-preview-7", token=bed.token)
    until("the preview and its data to go", lambda: not bed.where("shop-preview-7-store") and "shop-preview-7" not in volumes(), 180)
