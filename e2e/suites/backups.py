"""Backups on the servers and in a bucket, restores, and going back in time."""

import json

from bed import ACCESS, SECRET, check, docker, until
from suites._shared import POSTGRES, client, pause, psql, reachable, settled, suite

LAYOUTS = ["single", "pair", "three"]
scenarios, scenario = suite()

many = lambda layout: layout.workers > 1


GOOD = {"endpoint": "http://s3:9000", "region": "us-east-1", "bucket": "backups", "path_style": True, "access_key": ACCESS, "secret_key": SECRET}


def bed(layout):
    return {"bucket": "backups"}


def source(copies, extra=""):
    return f"""
[databases.main]
engine = "postgres"
version = "18"
copies = {copies}
settings = {{ archive_timeout = "10s" }}
{extra}
""" + client(image=POSTGRES, extra='databases = { main = "shop" }') + client("files", extra='volumes = { data = "/data" }')


def copies(b):
    return min(2, b.layout.workers)


def files(b, script):
    return b.where("files")[0].inside("files", script)


def back_up(b, service, where):
    where.api("POST", f"/services/{service}/backups")
    return max((x for x in where.api("GET", "/backups") if x["service"] == service and x["kind"] == "manual"), key=lambda x: x["created_at"])["id"]


@scenario("the bucket from the config is connected and works")
def connected(b):
    view = lambda: b.main.api("GET", "/backups/offsite")
    until("the bucket to be connected", lambda: view()["target"]["bucket"] == "backups" and view()["has_backup_key"], 60)
    b.deploy(source(copies(b)))
    settled(b, copies=copies(b))
    reachable(b)
    psql(b, "create table t(v text); insert into t values ('first')")
    files(b, "echo first > /data/x; mkdir -p /data/.hidden; echo h > /data/.hidden/h; ln -s x /data/link; chown 123:456 /data/x")


@scenario("a volume comes back exactly as it was")
def volume(b):
    home = b.where("files")[0]
    id = back_up(b, "files", home)
    files(b, "echo changed > /data/x; echo new > /data/new; rm -r /data/.hidden /data/link")
    home.api("POST", f"/services/files/backups/{id}/restore")
    look = lambda: files(b, "cat /data/x /data/link /data/.hidden/h; stat -c %u:%g /data/x; ls /data")
    until("the backup to be back", lambda: look() == "first\nfirst\nh\n123:456\nlink\nx", 60)
    kinds = [x["kind"] for x in home.api("GET", "/backups") if x["service"] == "files"]
    check("before_restore" in kinds, "restoring kept no way back")


@scenario("a backup is refused while its bucket or service doesn't exist")
def unknown(b):
    b.main.api("POST", "/services/ghost/backups", want=404)
    b.main.api("POST", "/services/files/backups/123/restore", want=404)


@scenario("a database goes back to a second")
def rewind(b):
    writer = b.writer("main")
    back_up(b, "main", writer)
    psql(b, "create table bulk(v int, x text); insert into bulk select i, repeat('x', 300) from generate_series(1, 300000) i; create index on bulk(x, v)")
    psql(b, "insert into t values ('kept')")
    psql(b, "create extension if not exists vector; create table places(name text, spot vector(3)); insert into places values ('near', '[1,0,1]'), ('far', '[9,9,9]')")
    pause(3)
    at = int(writer.sh("date +%s"))
    pause(3)
    psql(b, "delete from t; insert into t values ('mistake')")
    until("the moment to be covered", lambda: (writer.api("GET", "/services/main/database/rewind") or {}).get("to", 0) >= at, 90)
    writer.api("POST", "/services/main/database/rewind", {"at": at}, timeout=300)
    until("the database to be back", lambda: psql(b, "select v from t order by v") == "first\nkept", 120)
    check(psql(b, "select count(*) from bulk") == "300000", "going back lost some of the changes before that second")
    check(psql(b, "select name from places order by spot <-> '[1,0,0]' limit 1") == "near", "vectors didn't come back")
    psql(b, "drop table bulk, places")
    psql(b, "insert into t values ('after')")
    settled(b, copies=copies(b))
    if copies(b) > 1:
        until("the standby to agree", lambda: b.standby("main").sql("main", "select count(*) from t", inside="shop") == "3", 120)


@scenario("backups and changes reach the bucket, and nothing there is readable")
def encrypted(b):
    writer = b.writer("main")
    psql(b, "insert into t values ('needle-in-the-bucket')")
    files(b, "echo needle-in-the-bucket > /data/needle")
    back_up(b, "main", writer)
    back_up(b, "files", b.where("files")[0])
    listed = lambda: {s["service"]: s for s in b.main.api("GET", "/backups/offsite/backups")["services"]}
    until("both backups to be uploaded", lambda: {"main", "files"} <= set(listed()), 180)
    until("the database's changes to be uploaded", lambda: listed()["main"]["rewind"], 180)
    found = docker("exec", f"{b.name}-s3", "grep", "-rlE", "needle|CREATE TABLE|postgres", "/data/backups", check=False).stdout
    check(not found, f"these can be read in the bucket: {found[:300]}")
    names = " ".join(b.objects())
    check("needle" not in names, "file names are readable in the bucket")


@scenario("a second before a restore can still be reached after it")
def before_restore(b):
    writer = b.writer("main")
    id = back_up(b, "main", writer)
    psql(b, "insert into t values ('undone')")
    pause(3)
    at = int(writer.sh("date +%s"))
    pause(3)
    psql(b, "insert into t values ('later')")
    window = lambda: next(s for s in b.main.api("GET", "/backups/offsite/backups")["services"] if s["service"] == "main")["rewind"]
    until("the moment to be uploaded", lambda: window()["to"] > at, 180)
    writer.api("POST", f"/services/main/backups/{id}/restore", timeout=300)
    until("the restore to show", lambda: "undone" not in psql(b, "select v from t"), 60)
    settled(b, copies=copies(b))
    psql(b, "insert into t values ('a new history')")
    seen = window()["to"]
    until("the new history to be uploaded", lambda: window()["to"] > seen, 180)
    writer = b.writer("main")
    writer.api("POST", "/backups/offsite/restore", {"service": "main", "at": at}, want=202)
    until("the moment to be back", lambda: (lambda t: "undone" in t and "later" not in t and "a new history" not in t)(psql(b, "select v from t")), 240)
    settled(b, copies=copies(b))


@scenario("a service that's gone is restored from the bucket")
def one_from_bucket(b):
    home = b.where("files")[0]
    files(b, "rm /data/needle")
    home.api("POST", "/backups/offsite/restore", {"service": "files"}, want=202)
    until("the file to be back", lambda: "needle" in files(b, "cat /data/needle"), 120)


@scenario("a bucket that's down raises an alert, then catches up")
def outage(b):
    s3 = f"{b.name}-s3"
    docker("stop", "-t", "1", s3)
    home = b.where("files")[0]
    files(b, "echo during > /data/outage")
    reply = b.main.request("PUT", "/api/backups/offsite", GOOD | {"recovery_key": b.key}, b.admin)
    check(reply.status >= 400 and "different key" not in reply.text, f"an unreachable bucket was blamed on the key: {reply}")
    until("a backup to be made", lambda: back_up(b, "files", home), 60)
    until("the problem to show", lambda: home.api("GET", "/backups/offsite")["status"]["problem"], 180)
    docker("start", s3)
    until("the backup to be uploaded", lambda: (lambda s: not s["problem"] and not s["waiting"])(home.api("GET", "/backups/offsite")["status"]), 240)


@scenario("wrong keys, a missing bucket and a wrong recovery key are refused")
def refused(b):
    good = GOOD | {"recovery_key": b.key}
    for change in ({"secret_key": "wrong"}, {"bucket": "nowhere"}, {"recovery_key": "f" * 64}, {"recovery_key": "nonsense"}, {"endpoint": "ftp://s3"}, {"endpoint": "http://nowhere:1"}):
        reply = b.main.request("PUT", "/api/backups/offsite", {**good, **change}, b.admin)
        check(reply.status >= 400, f"{change} was taken: {reply}")
    check(b.main.api("GET", "/backups/offsite")["target"]["bucket"] == "backups", "a refused change replaced the bucket")
    b.main.api("PUT", "/backups/offsite", good)


@scenario("backups set in the deploy file apply and can't be changed elsewhere")
def policies(b):
    policy = '\n[databases.main.backups]\nevery = "7d"\ndays = ["sunday"]\nstart = 1\nkeep = { weekly = 2 }\nrewind = "2d"\nbucket = { rewind = "7d" }\n'
    b.deploy(source(copies(b), policy))
    writer = b.writer("main")
    saved = until("the policy to arrive", lambda: writer.api("GET", "/backups/policy")["services"].get("main"), 60)
    check("sunday" in json.dumps(saved).lower() or "6" in json.dumps(saved), f"the policy is {saved}")
    writer.api("PUT", "/services/main/backups/policy", writer.api("GET", "/backups/policy")["policy"], want=409)
    b.deploy(source(copies(b)))
    until("the policy to go", lambda: not writer.api("GET", "/backups/policy")["services"].get("main"), 60)


@scenario("backups are copied to other servers, and a lost service's volume comes back from one", lambda layout: layout.fails_over)
def healed(b):
    b.deploy(source(copies(b)) .replace('volumes = { data = "/data" }', 'volumes = { data = "/data" }\nheal_after = "1m"'))
    home = b.where("files")[0]
    files(b, "echo survivor > /data/survivor")
    id = until("a backup to be made", lambda: back_up(b, "files", home), 60)
    other = next(s for s in b.workers if s is not home)
    other.admin()
    until("a copy on another server", lambda: any(x["service"] == "files" and x["id"] == id for s in b.workers if s is not home for x in s.api("GET", "/backups")), 180)
    home.stop(kill=True)
    moved = until("the service to run elsewhere", lambda: next((s for s in b.workers if s is not home and s.containers("files")), None), 300)
    until("its data to be there", lambda: moved.inside("files", "cat /data/survivor") == "survivor", 60)
    home.start()
    until("only one copy to run", lambda: len(b.where("files")) == 1, 180)
    check(files(b, "cat /data/survivor") == "survivor", "the data is gone after the server came back")
