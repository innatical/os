"""Losing every server while a database is on cloud disks, and then the disks too. Only runs on real servers, since the disks are real ones."""

import os
import time

from bed import Bed, check, until
from layouts import LAYOUTS as LAYOUTS_BY_NAME
from suites._shared import POSTGRES, client, pause, psql, reachable, suite
from suites.disks import at_cloud, disks, mark, mounted

LAYOUTS = ["pair"]
ON = "digitalocean"
STOP = True
scenarios, scenario = suite()

SOURCE = """
[databases.main]
engine = "postgres"
version = "18"
copies = 2
synchronous = true
disk = "10g"
settings = { archive_timeout = "10s" }
""" + client(image=POSTGRES, copies='"every"', extra='databases = { main = "shop" }')


def bed(layout):
    return {"bucket": "backups"}


def notes(b):
    return set(psql(b, "select v from t", check=False).splitlines())


def detach(b, name):
    import real
    disk = at_cloud(b, name)
    for droplet in disk["droplet_ids"]:
        real.api("POST", f"/volumes/{disk['id']}/actions", {"type": "detach", "droplet_id": droplet, "region": disk["region"]["slug"]})
    until(f"{name} to be detached", lambda: at_cloud(b, name)["droplet_ids"] == [], 90)


def lose(b):
    for name in list(b.servers):
        b.destroy(name)


def bring_back(b, turn, layout=None):
    layout = layout or b.layout
    new = b.next = Bed(f"disksgone-{turn}", servers=layout.servers, bucket="backups", key=b.key, shared=b)
    new.layout = layout
    until("the bucket to be connected", lambda: new.main.api("GET", "/backups/offsite")["target"], 60)
    found = until("the lost cluster's copy", lambda: next((c for c in new.main.api("GET", "/backups/offsite/clusters")["clusters"] if not c["mine"]), None), 60)
    new.main.api("POST", "/backups/offsite/restore-cluster", {"id": found["id"]}, want=202)

    def finished():
        now = new.main.api("GET", "/backups/offsite")["status"]["recovery"]
        check(now["step"] != "stopped", f"it stopped: {now}")
        return now["step"] == "done"
    until("the cluster to be back", finished, 400)
    return new


@scenario("a database on disks is backed up to the bucket")
def fill(b):
    b.main.api("POST", "/secrets/server", {"name": "DIGITALOCEAN_TOKEN", "value": os.environ["DIGITALOCEAN_TOKEN"]})
    try:
        b.deploy(SOURCE, seconds=600)
    finally:
        mark(b)
    reachable(b)
    psql(b, "create table t(v text); insert into t values ('in the backup')")
    b.writer("main").api("POST", "/services/main/backups")
    listed = lambda: next((s for s in b.main.api("GET", "/backups/offsite/backups")["services"] if s["service"] == "main"), {})
    until("it to be uploaded", listed, 180)
    pause(2)
    written = int(time.time())
    pause(2)
    psql(b, "insert into t values ('after the backup')")
    psql(b, "select pg_switch_wal()", check=False)
    until("the change to be uploaded", lambda: (listed()["rewind"] or {}).get("to", 0) > written, 400)
    b.on = {d["name"] for d in disks(b)}
    check(len(b.on) == 2, f"the disks are {b.on}")
    copied = lambda: next((c for c in b.main.api("GET", "/backups/offsite/clusters")["clusters"] if c["mine"] and "main" in c["services"]), None)
    until("a copy of the cluster", copied, 180)
    pause(70)


@scenario("trying a recovery elsewhere doesn't take the disks from the cluster that's running")
def drill(b):
    before = {name: at_cloud(b, name)["droplet_ids"] for name in b.on}
    new = bring_back(b, "drill", LAYOUTS_BY_NAME["two"])
    until("it to say why", lambda: "Detach it" in str(new.view()), 120)
    pause(20)
    check({name: at_cloud(b, name)["droplet_ids"] for name in b.on} == before, "it took a disk from the running cluster")
    check(not new.where("main"), "the database started without its disks")
    psql(b, "insert into t values ('during the drill')")
    b.replicating("main")
    lose(new)


@scenario("every server is lost, and the database starts on its disks with everything it had")
def on_the_disks(b):
    lose(b)
    for name in b.on:
        detach(b, name)
    with b.timed("seconds until the database was back on its disks"):
        new = bring_back(b, "disks")
        until("both copies to run", lambda: len(new.where("main")) == 2, 400)
        until("the database to answer", lambda: "in the backup" in notes(new), 180)
    check(notes(new) == {"in the backup", "after the backup", "during the drill"}, f"it holds {notes(new)}")
    found = disks(new)
    check({d["name"] for d in found} == b.on, f"it made other disks: {found}")
    check(all(any(mounted(new, s, d["name"]) for d in found) for s in new.workers), "a copy isn't on a disk")
    new.replicating("main")


@scenario("with the disks gone too, the data comes from the bucket onto new disks")
def from_the_bucket(b):
    import real
    new = b.next
    psql(new, "select pg_switch_wal()", check=False)
    pause(30)
    lose(new)
    for name in b.on:
        detach(b, name)
        real.api("DELETE", f"/volumes/{at_cloud(b, name)['id']}")
    until("the disks to be gone", lambda: not any(at_cloud(b, name) for name in b.on), 60)
    try:
        with b.timed("seconds until the database was back from the bucket"):
            last = bring_back(b, "bucket")
            until("both copies to run", lambda: len(last.where("main")) == 2, 600)
            until("the database to answer", lambda: "in the backup" in notes(last), 180)
    finally:
        mark(b.next)
    check({"in the backup", "after the backup"} <= notes(last), f"it holds {notes(last)}")
    until("both to be on new disks", lambda: len([d for d in disks(last) if d["used"]]) == 2, 300)
    check(not {d["name"] for d in disks(last)} & b.on, "it counts disks that are gone")
    last.replicating("main")
