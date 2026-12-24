"""Alerts, webhooks and metrics."""

import hashlib
import hmac

from bed import check, until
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
    until("the crash to be reported", lambda: "app" in str(bed.alerts()) or "app" in bed.view()["activity"]["failures"], 240)
    bed.deploy(client("app"))
    until("it to resolve", lambda: "app" not in str(bed.alerts()), 180)
