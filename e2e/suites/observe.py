"""Alerts, webhooks, metrics, roles and the audit log."""

import hashlib
import hmac

from bed import PASSWORD, check, until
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


@scenario("roles, tokens and the audit log work on every server", lambda layout: layout.cluster and len(layout.servers) > 1)
def roles(bed):
    bed.deploy(web(health=False) + "\n[projects.shop]\n")
    bed.main.api("PUT", "/dev/projects/shop", {"source": client("cart")})
    until("the project to run", lambda: bed.where("cart"), 120)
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
        check([item["name"] for item in seen["items"]] == ["cart"], f"they see {seen['items']}")
    other.api("PUT", "/deploy/services/cart/secrets/KEY", {"value": "hush"}, token=session)
    other.api("PUT", "/deploy/services/web/secrets/KEY", {"value": "hush"}, token=session, want=403)
    other.api("PUT", "/dev/projects/shop", {"source": client("cart")}, token=made["secret"], want=403)
    log = bed.main.api("GET", "/audit?who=kit")
    check(not log["unreachable"], f"the log is missing {log['unreachable']}")
    kept = {(e["action"], e["target"], e["result"]) for e in log["entries"]}
    check({("Set a secret", "KEY for cart", "done"), ("Set a secret", "KEY for web", "refused")} <= kept, f"the log has {kept}")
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
