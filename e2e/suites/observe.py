"""Alerts, webhooks, metrics, roles and the audit log."""

import hashlib
import hmac
import json

from bed import PASSWORD, PYTHON, check, until
from suites._shared import client, pause, suite, web

LAYOUTS = ["standalone", "single", "pair"]
scenarios, scenario = suite()

clustered = lambda layout: layout.cluster


@scenario("a webhook gets signed messages, and a new secret replaces the old one")
def webhook(bed):
    main = bed.main
    for bad in ("nonsense", "ftp://hooks:8000", "file:///etc/passwd"):
        main.api("PUT", "/alerts/webhook", {"url": bad}, want=(400, 422))
    secret = main.api("PUT", "/alerts/webhook", {"url": "http://hooks:8000/alerts"})["secret"]
    main.api("POST", "/alerts/webhook/test", {})
    verify(bed, secret)
    new = main.api("POST", "/alerts/webhook/secret")["secret"]
    check(new != secret, "the secret didn't change")
    main.api("POST", "/alerts/webhook/test", {})
    verify(bed, new)
    main.api("POST", "/alerts/webhook/test", {"url": "http://nowhere:1/"}, want=502)


def verify(bed, secret):
    got = until("the webhook to arrive", bed.hooks, 30)[-1]
    head = {k.lower(): v for k, v in got["headers"].items()}
    want = "sha256=" + hmac.new(secret.encode(), f"{head['x-innos-timestamp']}.{got['body']}".encode(), hashlib.sha256).hexdigest()
    check(hmac.compare_digest(want, head["x-innos-signature"]), "the signature doesn't match")


@scenario("a database's server going down alerts, reaches the webhook and resolves", lambda layout: layout.fails_over)
def server_down(bed):
    bed.deploy('[databases.main]\nengine = "redis"\ncopies = 2\n')
    until("both copies", lambda: len(bed.where("main")) == 2, 120)
    gone = bed.writer("main")
    before = len(bed.hooks())
    gone.stop(kill=True)
    until("the webhook", lambda: any("main" in h["body"] for h in bed.hooks()[before:]), 120)
    gone.start()
    until("it to resolve", lambda: not any("db:main" in a["key"] for a in bed.alerts()), 240)


@scenario("metrics need the token and follow the format")
def metrics(bed):
    main = bed.main
    check(main.request("GET", "/metrics").status == 401, "metrics are open")
    token = main.api("GET", "/metrics/token")["token"]
    page = main.request("GET", "/metrics", token=token)
    check(page.status == 200 and "innos_build_info" in page.text, f"metrics answered {page}")
    bad = [l for l in page.text.splitlines() if l and not l.startswith("#") and not valid(l)]
    check(not bad, f"these lines aren't valid: {bad[:3]}")
    main.api("POST", "/metrics/token")
    check(main.request("GET", "/metrics", token=token).status == 401, "the old token still works")


def valid(line):
    name, _, value = line.rpartition(" ")
    try:
        float(value)
    except ValueError:
        return False
    return name[:1].isalpha()


@scenario("cluster metrics cover every server and service", clustered)
def cluster_metrics(bed):
    bed.deploy(web(copies=min(2, bed.layout.workers)))
    token = bed.main.api("GET", "/metrics/token")["token"]
    page = lambda: bed.main.request("GET", "/metrics/cluster", token=token).text
    until("every server to be in the metrics", lambda: all(s.hostname in page() for s in bed.servers.values()), 60)
    ups = [l for l in page().splitlines() if l.startswith("innos_service_up") and '"web"' in l]
    check(len(ups) == min(2, bed.layout.workers) and all(l.endswith(" 1") for l in ups), f"web's metrics are {ups}")


@scenario("events reach a service, a webhook and an open stream, once and in order", clustered)
def events(bed):
    hook = '\n[webhooks.all]\nurl = "http://hooks:8000/events"\nsecret = "${HOOK_SECRET}"\n'
    bed.main.api("POST", "/secrets/server", {"name": "HOOK_SECRET", "value": "e2e"})
    source = lambda text, copies: web(text=text, copies=copies) + client("app", extra='api = ["see"]') + hook
    bed.deploy(source("one", 1))
    app = bed.where("app")[0]
    listen = 'wget -qO- --header "Authorization: Bearer $INNOS_TOKEN" --header "Accept: text/event-stream" $INNOS_API_URL/events'
    app.inside("app", f"({listen} > /tmp/stream) >/dev/null 2>&1 &")
    pause(3)
    after = bed.main.api("GET", "/v1/events")["next"]
    sent = lambda: [json.loads(h["body"]) for h in bed.hooks() if h["path"] == "/events"]
    bed.deploy(source("two", min(2, bed.layout.workers)))
    until("the webhook to hear that the deploy finished", lambda: any(e["id"] > after and e["type"] == "deploy.finished" for e in sent()), 60)
    ids = [e["id"] for e in sent()]
    check(ids == sorted(set(ids)), f"the webhook got {ids}")
    kept = [e["id"] for e in bed.main.api("GET", f"/v1/events?after={after}")["events"]]
    check([id for id in ids if id > after] == kept[: len([id for id in ids if id > after])], f"the webhook got {ids}, and the list has {kept}")
    until("the stream to have it too", lambda: "deploy.finished" in app.inside("app", "cat /tmp/stream"), 30)
    for server in bed.servers.values():
        there = [e["id"] for e in server.api("GET", f"/v1/events?after={after}")["events"]]
        check(there[: len(kept)] == kept, f"{server.name} has {there} and not {kept}")
    got = [h for h in bed.hooks() if h["path"] == "/events"][-1]
    head = {k.lower(): v for k, v in got["headers"].items()}
    want = "sha256=" + hmac.new(b"e2e", f"{head['x-innos-timestamp']}.{got['body']}".encode(), hashlib.sha256).hexdigest()
    check(want == head["x-innos-signature"], "the signature doesn't match")
    check(app.inside("app", 'wget -qO- -S --header "Authorization: Bearer $INNOS_TOKEN" $INNOS_API_URL/services/web/logs 2>&1', check=False).count("403"),
          "a service without logs read them")


CHECK = """
import http.server, json
class Check(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        asked = json.loads(self.rfile.read(int(self.headers["content-length"])))
        bad = "echo " + "nope" in asked["file"]
        reply = json.dumps({"allow": not bad, "reason": "It has a bad word."}).encode()
        self.send_response(200)
        self.send_header("content-length", str(len(reply)))
        self.end_headers()
        self.wfile.write(reply)
http.server.ThreadingHTTPServer(("", 8080), Check).serve_forever()
"""


@scenario("a check run as a service can refuse a deploy, and an admin can go around it", clustered)
def checked(bed):
    source = lambda text: f"""
[checks.policy]
service = "policy"

[services.policy]
image = "{PYTHON}"
command = ["python3", "-Iuc", {json.dumps(CHECK)}]
port = 8080
background = true
init = true
""" + web(text=text)
    try:
        bed.deploy(source("fine"))
        put = lambda text, **extra: bed.main.request("PUT", "/api/deploy", {"source": source(text), **extra}, bed.main.admin())
        let_through = lambda reply: check(reply.status == 200, f"it answered {reply}") or True
        until("the check to let a deploy through", lambda: let_through(put("good")), 60)
        reply = put("nope")
        check(reply.status == 409 and "It has a bad word." in reply.text, f"the check answered {reply}")
        check("echo nope" not in bed.view()["file"], "a refused file was deployed")
        for server in bed.where("policy"):
            server.sh("docker stop " + " ".join(server.containers("policy")))
        reply = put("good again")
        check(reply.status == 409, f"it went ahead without an answer: {reply}")
    finally:
        done = bed.main.request("PUT", "/api/deploy", {"source": web(), "skip_checks": True}, bed.main.admin())
        check(done.status == 200, f"an admin couldn't go around the check: {done}")


@scenario("roles, tokens and the audit log work on every server", lambda layout: layout.cluster and len(layout.servers) > 1)
def roles(bed):
    bed.deploy(web(health=False) + "\n[projects.shop]\n")
    bed.main.api("PUT", "/dev/projects/shop", {"source": client("cart")})
    until("the project to run", lambda: bed.where("shop-cart"), 120)
    password = "a password for the test"
    bed.main.api("POST", "/people", {"username": "kit", "password": password, "role": "limited", "confirm": PASSWORD})
    kit = next(p["id"] for p in bed.main.api("GET", "/people")["people"] if p["name"] == "kit")
    bed.main.api("PUT", f"/people/{kit}/roles", {"roles": [{"role": "developer", "project": "shop"}]})
    made = bed.main.api("POST", "/dev/tokens", {"name": "watcher", "roles": [{"role": "viewer", "project": "shop"}]})
    other = next(s for s in bed.servers.values() if s is not bed.main)

    def sign_in():
        reply = other.request("POST", "/api/login", {"username": "kit", "password": password})
        return reply.json["token"] if reply.status == 200 else None

    session = until("kit to reach the other server", sign_in, 60)
    for who in (session, made["secret"]):
        seen = until("the roles to reach the other server", lambda: other.request("GET", "/api/dev/deploy", token=who).status == 200
                     and other.api("GET", "/dev/deploy", token=who), 60)
        check([item["name"] for item in seen["items"]] == ["shop-cart"], f"they see {seen['items']}")
    other.api("PUT", "/deploy/services/shop-cart/secrets/KEY", {"value": "hush"}, token=session)
    other.api("PUT", "/deploy/services/web/secrets/KEY", {"value": "hush"}, token=session, want=403)
    other.api("PUT", "/dev/projects/shop", {"source": client("cart")}, token=made["secret"], want=403)
    log = bed.main.api("GET", "/audit?who=kit")
    check(not log["unreachable"], f"the log is missing {log['unreachable']}")
    kept = {(e["action"], e["target"], e["result"]) for e in log["entries"]}
    check({("Set a secret", "KEY for shop-cart", "done"), ("Set a secret", "KEY for web", "refused")} <= kept, f"the log has {kept}")
    bed.main.api("DELETE", f"/people/{kit}")
    until("kit to lose access everywhere", lambda: other.request("GET", "/api/deploy", token=session).status == 401, 60)
    bed.main.api("DELETE", f"/dev/tokens/{made['token']['id']}")


@scenario("a server going offline alerts and resolves, even with nothing on it", lambda layout: layout.fails_over)
def offline(bed):
    server = next(s for s in bed.workers if s is not bed.main)
    lost = f"cluster:server:{bed.id(server.name)}"
    raised = lambda: any(a["key"] == lost for a in bed.alerts())
    check(not raised(), "it's reported offline while it's up")
    server.stop(kill=True)
    pause(45)
    check(not raised(), "a short restart already alerts")
    until("the alert", raised, 180)
    server.start()
    until("it to resolve", lambda: not raised(), 120)


@scenario("a service that keeps crashing raises an alert that resolves once fixed", clustered)
def crashing(bed):
    broken = client("app").replace('["sleep", "infinity"]', '["sh", "-c", "sleep 1; exit 1"]')
    bed.deploy(broken, wait=False)
    raised = lambda: any(a["key"].startswith("cluster:service:app:") for a in bed.alerts())
    until("the alert", raised, 360)
    bed.deploy(client("app"))
    until("it to resolve", lambda: not raised(), 180)
