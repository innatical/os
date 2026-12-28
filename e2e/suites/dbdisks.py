"""Databases in the deploy file on cloud disks, one for each copy. Only runs on real servers, since the disks are real ones."""

import os
import time

from bed import check, until
from suites._shared import POSTGRES, client, psql, settled, suite
from suites.disks import at_cloud, disks, mark, mounted, saved, start_saving

LAYOUTS = ["three"]
ON = "digitalocean"
scenarios, scenario = suite()


def source(copies=2, size=10, more=""):
    return f"""
[databases.main]
engine = "postgres"
version = "18"
copies = {copies}
disk = "{size}g"
{'synchronous = true' if copies > 1 else ''}
{more}
""" + client(image=POSTGRES, copies='"every"', extra='databases = { main = "shop" }')


def deploy(bed, text):
    try:
        bed.deploy(text, seconds=600)
    finally:
        mark(bed)


def held(bed, database="main"):
    """The disk of each server that has one for the database."""
    return {d["server"].removeprefix("innos-"): d["name"] for d in disks(bed) if d["service"] == database and d["server"]}


def each_has_its_own(bed, servers):
    found = held(bed)
    check(sorted(found) == sorted(s.name for s in servers), f"the disks are {disks(bed)}")
    check(len(set(found.values())) == len(servers), f"copies share a disk: {found}")
    for server in servers:
        name = found[server.name]
        check(mounted(bed, server, name), f"{name} isn't mounted on {server.name}")
        on = at_cloud(bed, name)["droplet_ids"]
        check(on == [server.machine.id], f"DigitalOcean has {name} on {on}, not {server.machine.id}")


def up(bed):
    until("every server to be up again", lambda: all(m["health"] == "up" for m in bed.members()), 120)


def answers(bed, server, seconds=120):
    until("the database to answer", lambda: psql(bed, "select 1", via=server, check=False) == "1", seconds)


@scenario("each copy of a database gets a disk of its own")
def starts(bed):
    bed.main.api("POST", "/secrets/server", {"name": "DIGITALOCEAN_TOKEN", "value": os.environ["DIGITALOCEAN_TOKEN"]})
    with bed.timed("seconds to start two copies on new disks"):
        deploy(bed, source())
        settled(bed)
    each_has_its_own(bed, bed.where("main"))
    check(all(d["used"] for d in disks(bed)), f"a disk counts as unused: {disks(bed)}")
    answers(bed, bed.main)
    psql(bed, "create table kept (n int primary key); create table notes (text text); insert into notes values ('first')")


@scenario("the standby takes over in seconds, and the lost copy's disk moves to the third server")
def takes_over(bed):
    if bed.writer("main") is bed.main:
        to = bed.standby("main")
        bed.main.api("POST", "/deploy/databases/main/switch", {"server": bed.id(to.name)})
        until("the other copy to take the writes", lambda: bed.writer("main") is to, 60)
        settled(bed)
    gone, standby = bed.writer("main"), bed.standby("main")
    third = next(s for s in bed.workers if s not in (gone, standby))
    moving = held(bed)[gone.name]
    standby.admin()
    start_saving(bed, standby)
    gone.stop(kill=True)
    began = time.monotonic()
    until("the standby to take over", lambda: bed.writer("main", standby) is standby, 60)
    bed.measure("seconds until the standby took over", round(time.monotonic() - began))
    check(not third.containers("main"), "a third copy was made before the disk could move")
    until("the disk's copy to run on the third server", lambda: third.containers("main"), 420)
    bed.measure("seconds until the disk had moved", round(time.monotonic() - began))
    follows = "select status from pg_stat_wal_receiver"
    until("the copy on the moved disk to follow", lambda: third.sql("main", follows, check=False) == "streaming", 240)
    saved(bed, standby, "its writer is lost")
    gone.start()
    up(bed)
    until("the old copy to be gone", lambda: not gone.containers("main", all=True), 180)
    check(held(bed)[third.name] == moving, f"another disk was made instead of moving {moving}: {held(bed)}")
    check(len(disks(bed)) == 2, f"there are {len(disks(bed))} disks")
    each_has_its_own(bed, [standby, third])


@scenario("the disks grow without losing anything")
def grows(bed):
    bed.deploy(source(size=11), seconds=600)
    servers = bed.where("main")
    until("both disks to grow", lambda: all(at_cloud(bed, d["name"])["size_gigabytes"] == 11 for d in disks(bed)), 180)
    room = lambda server: int(server.inside("main", "df -k /var/lib/postgresql | tail -n 1").split()[1])
    until("Postgres to see the room", lambda: all(room(s) > 10.5 * 1024 * 1024 for s in servers), 120)
    each_has_its_own(bed, servers)
    check(psql(bed, "select text from notes") == "first", "the data is gone")


@scenario("a database with one copy moves with its disk when its server is lost")
def only_copy(bed):
    if bed.writer("main") is bed.main:
        to = bed.standby("main")
        bed.main.api("POST", "/deploy/databases/main/switch", {"server": bed.id(to.name)})
        until("the other copy to take the writes", lambda: bed.writer("main") is to, 60)
        settled(bed)
    gone = bed.writer("main")
    bed.deploy(source(copies=1, size=11), seconds=600)
    until("one copy", lambda: bed.where("main") == [gone], 180)
    spare = until("the other disk to be free", lambda: next((d for d in disks(bed) if not d["used"]), None), 60)
    used = held(bed)[gone.name]
    check(spare["name"] != used, "the disk in use counts as unused")
    refused = bed.main.request("DELETE", f"/api/deploy/disks/{used}", token=bed.main.admin()).status
    check(refused == 409, f"deleting the disk in use answered {refused}")
    bed.main.api("DELETE", f"/deploy/disks/{spare['name']}")
    check(not at_cloud(bed, spare["name"]), "DigitalOcean still has the disk that was deleted")
    left = [s for s in bed.workers if s is not gone]
    answers(bed, left[0])
    start_saving(bed, left[0])
    gone.stop(kill=True)
    began = time.monotonic()
    after = until("the database to run on another server", lambda: next((s for s in left if s.containers("main")), None), 420)
    answers(bed, left[0], 180)
    bed.measure("seconds until the only copy ran elsewhere", round(time.monotonic() - began))
    saved(bed, left[0], "its only server is lost")
    gone.start()
    up(bed)
    until("the old copy to be gone", lambda: not gone.containers("main", all=True), 180)
    each_has_its_own(bed, [after])
    check(psql(bed, "select text from notes", via=left[0]) == "first", "the data is gone")


@scenario("going back to two copies makes a disk for the second")
def second_again(bed):
    deploy(bed, source(size=11))
    settled(bed)
    each_has_its_own(bed, bed.where("main"))
    check(bed.standby("main").sql("main", "select text from notes", inside="shop") == "first", "the new copy doesn't have the data")


@scenario("a database that's already running moves onto disks with its data")
def moves_onto_disks(bed):
    plain = lambda disk: source(size=11, more=f"""
[databases.other]
engine = "postgres"
version = "18"
copies = 2
{disk}
""")
    bed.deploy(plain(""), seconds=600)
    settled(bed, "other")
    bed.writer("other").sql("other", "create table notes (text text); insert into notes values ('before')")
    deploy(bed, plain('disk = "10g"'))
    settled(bed, "other")
    found = held(bed, "other")
    check(len(found) == 2, f"its disks are {found}")
    for server in bed.where("other"):
        check(mounted(bed, server, found[server.name]), f"the disk isn't mounted on {server.name}")
        until("the copy to have the data", lambda: server.sql("other", "select text from notes", check=False) == "before", 60)
