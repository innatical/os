"""Servers that innos makes and deletes in a cloud account by itself. Only runs on real servers."""

import os

from bed import check, until
from suites._shared import POSTGRES, client, psql, reachable, settled, suite, web
from suites.disks import at_cloud, disks, mark, mounted

LAYOUTS = ["pair"]
ON = "digitalocean"
STOP = True
scenarios, scenario = suite()


def servers():
    import real
    return f"""
[servers]
min = 0
max = 1
idle_after = "1m"

[servers.digitalocean]
region = "{real.REGION}"
size = "{real.SIZES['server']}"
vpc = "{real.cloud.vpc}"
tags = ["{real.cloud.name}"]
ssh_keys = ["{real.cloud.key}"]
"""


def busy(copies):
    return web(copies=copies, extra='memory = "2g"')


DATABASE = """
[databases.main]
engine = "postgres"
version = "18"
copies = 2
synchronous = true
disk = "10g"
""" + client(image=POSTGRES, copies='"every"', extra='databases = { main = "shop" }')


def new_server(bed, known=()):
    import real
    found = until("innos to make a server", lambda: [(n, d) for n, d in real.cloud.made_by_innos().items() if n not in known], 240)
    check(len(found) == 1, f"it made {found}, and max is 1")
    server = bed.adopt(*found[0])
    until("it to join", lambda: any(m["name"] == found[0][0] and m["health"] == "up" for m in bed.members()), 180)
    return server


@scenario("a server is made when a copy has no room, and joins by itself")
def grows(bed):
    import real
    bed.main.api("POST", "/secrets/server", {"name": "DIGITALOCEAN_TOKEN", "value": os.environ["DIGITALOCEAN_TOKEN"]})
    check(not real.cloud.made_by_innos(), "there's a server from innos already")
    with bed.timed("seconds until the new server ran the copy"):
        bed.deploy(servers() + busy(3), wait=False)
        bed.extra = new_server(bed)
        until("the third copy to run there", lambda: bed.extra.containers("web"), 180)
    check(len(bed.where("web")) == 3, "a copy is missing")
    check(bed.member(bed.extra.name)["role"] != "voter", "the new server votes")


@scenario("it's deleted again when it isn't needed")
def shrinks(bed):
    import real
    bed.deploy(servers() + busy(2))
    check(bed.extra not in bed.where("web"), "a copy stayed on the extra server instead of one of the cluster's own")
    until("innos to delete the server", lambda: not real.cloud.made_by_innos(), 300)
    until("the cluster to forget it", lambda: len(bed.members()) == 3, 60)
    bed.forget(bed.extra)
    check(len(bed.where("web")) == 2, "a copy is missing")
    left = [t["name"] for t in real.api("GET", "/tags?per_page=200")["tags"] if t["name"] == bed.extra.hostname]
    check(not left, "its tag is still there")


@scenario("when a server with a database is lost, a new one takes over its disk")
def replaces(bed):
    try:
        bed.deploy(servers() + DATABASE, seconds=600)
        settled(bed)
    finally:
        mark(bed)
    reachable(bed)
    psql(bed, "create table t(v text); insert into t values ('before')")
    lost, stays = bed.writer("main"), bed.standby("main")
    disk = next(d["name"] for d in disks(bed) if d["server"] == lost.hostname)
    with bed.timed("seconds until a new server had the lost one's disk"):
        lost.cut_power()
        until("the standby to take a write", lambda: "after" in psql(bed, "insert into t values ('after') returning v", check=False, via=stays), 60)
        new = new_server(bed)
        until("the disk to move there", lambda: at_cloud(bed, disk)["droplet_ids"] == [new.machine.id], 400)
        until("the copy to run there", lambda: new.containers("main"), 240)
    check(mounted(bed, new, disk), "the disk isn't mounted on the new server")
    follows = lambda: new.sql("main", "select status from pg_stat_wal_receiver", check=False) == "streaming"
    until("the copy to follow the writer", follows, 240)
    rows = lambda server: server.sql("main", "select v from t order by v", inside="shop", check=False)
    until("both copies to hold the same", lambda: rows(new) == rows(stays) and rows(new).startswith("after"), 60)
