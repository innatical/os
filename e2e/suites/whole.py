"""Losing every server: the bucket and its recovery key bring the whole cluster back."""

import time

from bed import PASSWORD, Bed, check, until
from layouts import LAYOUTS as ALL
from suites._shared import POSTGRES, client, pause, psql, reachable, suite

LAYOUTS = ["single", "pair"]
STOP = True
scenarios, scenario = suite()

NEXT = {"single": "pair", "pair": "single"}
KIT = "a password for the test"
SOURCE = """
[databases.main]
engine = "postgres"
version = "18"
settings = { archive_timeout = "10s" }

[projects.shop]
""" + client(image=POSTGRES, extra='databases = { main = "store" }\nsecrets = ["KEY"]') + client("files", extra='volumes = { data = "/data" }')


def bed(layout):
    return {"bucket": "backups"}


def clusters(b):
    return b.main.api("GET", "/backups/offsite/clusters")["clusters"]


@scenario("the bucket gets a copy of the cluster")
def fill(b):
    until("the bucket to be connected", lambda: b.main.api("GET", "/backups/offsite")["target"], 60)
    b.main.api("PUT", "/deploy/services/client/secrets/KEY", {"value": "hush"})
    b.deploy(SOURCE)
    b.main.api("PUT", "/dev/projects/shop", {"source": client("cart")})
    until("the project to run", lambda: b.where("shop-cart"), 120)
    b.main.api("POST", "/people", {"username": "kit", "password": KIT, "role": "limited", "confirm": PASSWORD})
    kit = next(p["id"] for p in b.main.api("GET", "/people")["people"] if p["name"] == "kit")
    b.main.api("PUT", f"/people/{kit}/roles", {"roles": [{"role": "developer", "project": "shop"}]})
    reachable(b)
    psql(b, "create table t(v text); insert into t values ('in the backup')")
    b.big = b.where("files")[0].inside("files", "echo safe > /data/x; dd if=/dev/urandom of=/data/big bs=1M count=40 2>/dev/null; sha256sum /data/big")
    for name, home in (("main", b.writer("main")), ("files", b.where("files")[0])):
        home.api("POST", f"/services/{name}/backups")
    listed = lambda: {s["service"]: s for s in b.main.api("GET", "/backups/offsite/backups")["services"]}
    until("both to be uploaded", lambda: {"main", "files"} <= set(listed()), 180)
    psql(b, "insert into t values ('after the backup')")
    pause(2)
    written = int(time.time())
    pause(2)
    psql(b, "insert into t select 'after the backup'")
    psql(b, "select pg_switch_wal()", check=False)
    until("the change to be uploaded", lambda: (listed()["main"]["rewind"] or {}).get("to", 0) > written, 400)
    whole = lambda c: c["mine"] and c["people"] == 2 and set(c["services"]) == {"main", "client", "files", "shop-cart"} and "shop" in c["projects"]
    until("a copy of the cluster", lambda: [c for c in clusters(b) if whole(c)], 180)


@scenario("every server is lost")
def lost(b):
    for name in list(b.servers):
        b.destroy(name)


@scenario("a new cluster of another size brings it all back")
def back(b):
    layout = ALL[NEXT[b.layout.name]]
    new = b.next = Bed(f"whole-{b.layout.name}-new", servers=layout.servers, bucket="backups", key=b.key, shared=b)
    new.layout = layout
    until("the bucket to be connected", lambda: new.main.api("GET", "/backups/offsite")["target"], 60)
    copy = until("the lost cluster's copy", lambda: next((c for c in clusters(new) if not c["mine"]), None), 60)
    check(copy["people"] == 2, f"the copy is {copy}")
    new.main.api("POST", "/backups/offsite/restore-cluster", {"id": copy["id"]}, want=202)

    def finished():
        now = new.main.api("GET", "/backups/offsite")["status"]["recovery"]
        check(now["step"] != "stopped", f"it stopped: {now}")
        return now if now["step"] == "done" else None

    until("the cluster to be back", finished, 400)
    until("its services to run", lambda: all(new.where(name) for name in ("main", "client", "files", "shop-cart")), 240)


@scenario("its data, secrets, people and deploys are what they were")
def same(b):
    new = b.next
    data = until("the app to see its data", lambda: psql(new, "select v from t").splitlines(), 120)
    check(set(data) == {"in the backup", "after the backup"}, f"the database holds {data}")
    check(new.where("files")[0].inside("files", "cat /data/x") == "safe", "the volume is empty")
    check(new.where("files")[0].inside("files", "sha256sum /data/big") == b.big, "the big file changed")
    check(new.where("client")[0].inside("client", "printenv KEY") == "hush", "the secret is gone")
    view = new.main.api("GET", "/dev/deploy", token=b.token)
    check(view["file"] == SOURCE and "shop" in view["projects"], f"the deploy is {view}")
    reply = new.main.request("POST", "/api/login", {"username": "kit", "password": KIT})
    check(reply.status == 200, f"kit can't sign in: {reply}")
    seen = new.main.api("GET", "/dev/deploy", token=reply.json["token"])
    check([item["name"] for item in seen["items"]] == ["shop-cart"], f"kit sees {seen['items']}")
    names = sorted(p["name"] for p in new.main.api("GET", "/people")["people"])
    check(len(names) == 2, f"the people are {names}")


@scenario("it goes on as the same cluster, and can't be brought back twice")
def onwards(b):
    new = b.next
    known = {c["id"].split("/")[0]: c for c in clusters(new)}
    first = next(c for c in known.values() if set(c["services"]) == {"main", "client", "files", "shop-cart"})
    until("its copies to go on where they were", lambda: any(c["mine"] and c["id"].split("/")[0] == first["id"].split("/")[0] for c in clusters(new)), 60)
    reply = new.main.request("POST", "/api/backups/offsite/restore-cluster", {"id": first["id"]}, new.admin)
    check(reply.status == 409 and "already_deployed" in str(reply), f"bringing it back again answered {reply}")
    new.deploy(SOURCE + client("extra"))
    pause(5)
    check(new.where("extra"), "a new deploy didn't start its service")
    new.close()
