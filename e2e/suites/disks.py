"""Postgres on a cloud disk that follows it between servers. Only runs on real servers, since the disk is a real one."""

import os
import time

from bed import check, until
from suites._shared import POSTGRES, client, pause, psql, suite
from suites.upgrade import keep_doing, longest_gap

LAYOUTS = ["pair"]
ON = "digitalocean"
scenarios, scenario = suite()

URL = "postgres://postgres:e2e@db.innos:5432/postgres"
SAVE = ('n=$(($(wc -l < /tmp/saves) + 1)); PGCONNECT_TIMEOUT=5 timeout 10 psql "$DATABASE_URL" '
        '-Atqc "insert into kept values ($n) returning n" 2>/dev/null')


def source(on=None, size="1g", database=True):
    """A pinned service can't move when its server is lost, so on is only for moving it on purpose."""
    db = f"""
[services.db]
image = "{POSTGRES}"
port = 5432
background = true
env = {{ POSTGRES_PASSWORD = "e2e", PGDATA = "/var/lib/postgresql/18/docker" }}
volumes = {{ data = {{ path = "/var/lib/postgresql", disk = "{size}" }} }}
health = {{ command = "pg_isready -U postgres -h 127.0.0.1", interval = "2s", start = "60s" }}
{f'on = "{on.hostname}"' if on else ""}
"""
    return (db if database else "") + client(image=POSTGRES, copies='"every"', extra=f'env = {{ DATABASE_URL = "{URL}" }}')


def disks(bed):
    return bed.main.api("GET", "/deploy/disks")


def at_cloud(bed, name=None):
    """The disk as DigitalOcean sees it."""
    import real
    name = name or disks(bed)[0]["name"]
    return next((v for v in real.api("GET", "/volumes?per_page=200")["volumes"] if v["name"] == name), None)


def mark(bed):
    import real
    real.mark_disks(real.cloud.name, [{"id": s.machine.id} for s in bed.workers])


def mounted(bed, server, name=None):
    name = name or disks(bed)[0]["name"]
    return server.sh(f"grep '^/dev/disk/by-id/scsi-0DO_Volume_{name} ' /proc/mounts || true") != ""


def home(bed):
    found = bed.where("db")
    check(len(found) == 1, f"the database runs on {[s.name for s in found]}")
    return found[0]


def other(bed, server):
    return next(s for s in bed.workers if s is not server)


def is_on(bed, server):
    """It runs there and nowhere else, on the same disk, and DigitalOcean agrees."""
    until(f"the database to run on {server.name}", lambda: server.containers("db"), 240)
    until("the database to answer", lambda: psql(bed, "select 1", via=server) == "1", 120)
    check(bed.where("db") == [server], f"the database runs on {[s.name for s in bed.where('db')]}")
    check(mounted(bed, server), f"the disk isn't mounted on {server.name}")
    check(not mounted(bed, other(bed, server)), "the disk is still mounted on the other server")
    disk = at_cloud(bed)
    check(disk["droplet_ids"] == [server.machine.id], f"DigitalOcean has the disk on {disk['droplet_ids']}, not {server.machine.id}")


def numbers(bed, via):
    return {int(n) for n in psql(bed, "select n from kept", via=via).split()}


def saved(bed, server, what):
    """Every row that was confirmed is there. Rows are numbered by try, so each scenario starts a new table."""
    server.inside("client", "touch /tmp/stop")
    pause(3)
    lines = server.inside("client", "cat /tmp/saves").splitlines()
    confirmed = {int(line.split()[1]) for line in lines if line.partition(" ")[2].isdigit()}
    missing = confirmed - numbers(bed, server)
    check(not missing, f"{len(missing)} of {len(confirmed)} confirmed rows are gone: {sorted(missing)[:10]}")
    bed.measure(f"rows confirmed: {what}", len(confirmed))
    bed.measure(f"seconds without a saved row: {what}", longest_gap(lines, str.isdigit))


def start_saving(bed, server):
    psql(bed, "truncate kept", via=server)
    keep_doing(server, "client", SAVE, "/tmp/saves")
    pause(5)


@scenario("Postgres starts on a new disk")
def starts(bed):
    bed.main.api("POST", "/secrets/server", {"name": "DIGITALOCEAN_TOKEN", "value": os.environ["DIGITALOCEAN_TOKEN"]})
    try:
        with bed.timed("seconds to start on a new disk"):
            bed.deploy(source(), seconds=600)
    finally:
        mark(bed)
    server = home(bed)
    until("the database to answer", lambda: psql(bed, "select 1", via=server) == "1", 60)
    psql(bed, "create table kept (n int primary key); create table notes (text text); insert into notes values ('first')", via=server)
    is_on(bed, server)
    check(at_cloud(bed)["size_gigabytes"] == 1, f"the disk is {at_cloud(bed)}")


@scenario("it moves to another server on purpose with its data")
def moves(bed):
    before = home(bed)
    after = other(bed, before)
    start_saving(bed, after)
    bed.deploy(source(on=after), seconds=600)
    is_on(bed, after)
    saved(bed, after, "moving on purpose")
    check(psql(bed, "select text from notes", via=after) == "first", "the data didn't come along")


@scenario("a server that loses power and comes right back keeps the disk")
def reboots(bed):
    bed.deploy(source(), seconds=600)
    server = home(bed)
    start_saving(bed, other(bed, server))
    server.stop(kill=True)
    server.start()
    is_on(bed, server)
    saved(bed, other(bed, server), "a power cut and a restart")


@scenario("a server that loses power for good loses the disk to another one, and no saved row")
def lost(bed):
    gone = home(bed)
    left = other(bed, gone)
    start_saving(bed, left)
    gone.stop(kill=True)
    began = time.monotonic()
    until("the database to run on the server that's left", lambda: left.containers("db"), 420)
    until("the database to answer", lambda: psql(bed, "select 1", via=left) == "1", 120)
    bed.measure("seconds until it ran elsewhere", round(time.monotonic() - began))
    saved(bed, left, "its server is lost")
    check(at_cloud(bed)["droplet_ids"] == [left.machine.id], f"DigitalOcean has the disk on {at_cloud(bed)['droplet_ids']}")
    gone.start()
    until("every server to be up again", lambda: all(m["health"] == "up" for m in bed.members()), 120)
    until("the old copy to be gone", lambda: not gone.containers("db", all=True), 180)
    is_on(bed, left)


@scenario("a server that's cut off loses the disk too, and can take it back later")
def cut_off(bed):
    gone = home(bed)
    left = other(bed, gone)
    start_saving(bed, left)
    gone.cut()
    try:
        until("the database to run on the server that's left", lambda: left.containers("db"), 420)
        until("the database to answer", lambda: psql(bed, "select 1", via=left) == "1", 120)
        saved(bed, left, "its server is cut off")
        psql(bed, "insert into notes values ('after the cut')", via=left)
    finally:
        gone.join()
    until("every server to be up again", lambda: all(m["health"] == "up" for m in bed.members()), 120)
    until("the old copy to be gone", lambda: not gone.containers("db", all=True), 180)
    is_on(bed, left)
    bed.deploy(source(on=gone), seconds=600)
    is_on(bed, gone)
    check(psql(bed, "select text from notes order by 1", via=gone).split("\n") == ["after the cut", "first"], "the data isn't what was saved last")


@scenario("a backup of the disk can be restored")
def restores(bed):
    server = home(bed)
    until("a backup to start", lambda: server.request("POST", "/api/services/db/backups", token=server.admin()).status < 300, 60)
    made = until("the backup", lambda: next(b for b in server.api("GET", "/backups") if b["service"] == "db" and b["kind"] == "manual"), 60)
    until("the database to answer", lambda: psql(bed, "select 1", via=server) == "1", 60)
    psql(bed, "delete from notes", via=server)
    server.api("POST", f"/services/db/backups/{made['id']}/restore")
    until("the rows to come back", lambda: psql(bed, "select count(*) from notes", via=server) == "2", 120)
    is_on(bed, server)


@scenario("the disk grows without losing anything")
def grows(bed):
    server = home(bed)
    bed.deploy(source(size="2g"), seconds=600)
    is_on(bed, server)
    check(at_cloud(bed)["size_gigabytes"] == 2, f"the disk is {at_cloud(bed)}")
    room = int(server.inside("db", "df -k /var/lib/postgresql | tail -n 1").split()[1])
    check(room > 1.8 * 1024 * 1024, f"Postgres only sees {room} KB")
    check(psql(bed, "select count(*) from notes", via=server) == "2", "the data is gone")


@scenario("the disk outlives its service, and is only deleted when someone asks")
def outlives(bed):
    bed.deploy(source(database=False), seconds=300)
    until("the database to be gone", lambda: not bed.where("db"), 120)
    [disk] = disks(bed)
    check(not disk["used"] and at_cloud(bed), f"the disk went with its service: {disk}")
    bed.deploy(source(size="2g"), seconds=600)
    is_on(bed, home(bed))
    check(psql(bed, "select count(*) from notes", via=home(bed)) == "2", "the service came back without its data")
    check(bed.main.request("DELETE", f"/api/deploy/disks/{disk['name']}", token=bed.main.admin()).status == 409, "a disk that's in use could be deleted")
    bed.deploy(source(database=False), seconds=300)
    until("the database to be gone", lambda: not bed.where("db"), 120)
    import real
    until("the disk to be deleted", lambda: bed.main.request("DELETE", f"/api/deploy/disks/{disk['name']}", token=bed.main.admin()).status in (204, 404), 120)
    check(not disks(bed), f"the cluster still lists {disks(bed)}")
    check(not any(v["name"] == disk["name"] for v in real.api("GET", "/volumes?per_page=200")["volumes"]), "DigitalOcean still has the disk")
