"""Losing everything: a new cluster of another size restores from the bucket."""

import time

from bed import ACCESS, SECRET, Bed, check, until
from layouts import LAYOUTS as ALL
from suites._shared import POSTGRES, client, pause, psql, reachable, suite

LAYOUTS = ["single", "pair"]
STOP = True
scenarios, scenario = suite()

NEXT = {"single": "pair", "pair": "single"}


def bed(layout):
    return {"bucket": "backups"}


def source(copies):
    return f"""
[databases.main]
engine = "postgres"
version = "18"
copies = {copies}
settings = {{ archive_timeout = "10s" }}

[databases.books]
engine = "mysql"
version = "8.4"
memory = "700m"
""" + client(image=POSTGRES, extra='databases = { main = "shop" }') + client("files", extra='volumes = { data = "/data" }')


def books(b, query):
    return b.writer("books").inside("books", f'mysql -h 127.0.0.1 -uroot -p"$MYSQL_ROOT_PASSWORD" -N app -e "{query}"')


def rows(text):
    found = set(text.splitlines())
    check(found == {"in the backup", "after the backup"}, f"it holds {found}")
    return True


@scenario("the first cluster fills its bucket")
def fill(b):
    until("the bucket to be connected", lambda: b.main.api("GET", "/backups/offsite")["target"], 60)
    b.deploy(source(min(2, b.layout.workers)))
    reachable(b)
    psql(b, "create table t(v text); insert into t values ('in the backup')")
    b.where("files")[0].inside("files", "echo safe > /data/x")
    until("MySQL to take a write", lambda: books(b, "create table t(v text); insert into t values ('in the backup')") is not None, 120)
    for name in ("main", "books", "files"):
        where = b.where(name)[0] if name == "files" else b.writer(name)
        where.api("POST", f"/services/{name}/backups")
    listed = lambda: {s["service"]: s for s in b.main.api("GET", "/backups/offsite/backups")["services"]}
    until("all of them to be uploaded", lambda: {"main", "books", "files"} <= set(listed()), 180)
    psql(b, "insert into t values ('after the backup')")
    books(b, "insert into t values ('after the backup')")
    pause(2)
    b.moment = int(time.time())
    pause(2)
    psql(b, "insert into t values ('too late')")
    books(b, "insert into t values ('too late')")
    psql(b, "select pg_switch_wal()", check=False)
    books(b, "flush binary logs")
    for name in ("main", "books"):
        until(f"{name}'s later changes to be uploaded", lambda: (listed()[name]["rewind"] or {}).get("to", 0) > b.moment, 400)


@scenario("every server is lost")
def lost(b):
    for name in list(b.servers):
        b.destroy(name)


@scenario("a new cluster of another size with the same key sees the backups")
def fresh(b):
    layout = ALL[NEXT[b.layout.name]]
    b.next = Bed(f"recovery-{b.layout.name}-new", servers=layout.servers, bucket="backups", key=b.key, shared=b)
    b.next.layout = layout
    until("the bucket to be connected", lambda: b.next.main.api("GET", "/backups/offsite")["target"], 60)
    services = b.next.main.api("GET", "/backups/offsite/backups")["services"]
    check({s["service"] for s in services} == {"main", "books", "files"}, f"it sees {services}")
    check(not any(s["installed"] for s in services), "something is already installed")


@scenario("a cluster with another key can't read or take over the bucket")
def wrong_key(b):
    body = {"endpoint": "http://s3:9000", "region": "us-east-1", "bucket": "backups", "path_style": True, "access_key": ACCESS, "secret_key": SECRET, "recovery_key": "a" * 64}
    reply = b.next.main.request("PUT", "/api/backups/offsite", body, b.next.admin)
    check(reply.status >= 400, f"another key was taken: {reply}")
    check(b.next.main.api("GET", "/backups/offsite/backups")["services"], "trying broke the bucket")


@scenario("restoring everything brings the data back, and the deploy file adopts it", lambda layout: layout.name == "single")
def restore_all(b):
    new = b.next
    home = new.workers[0]
    chosen = until("the server to open the bucket", lambda: home.api("POST", "/backups/offsite/restore-all")["services"], 60)
    check(set(chosen) == {"main", "books", "files"}, f"it restores {chosen}")
    until("the volume to be back", lambda: home.inside("files", "cat /data/x") == "safe", 180)
    until("the database to be back", lambda: "in the backup" in home.sql("main", "select v from t", inside="shop"), 180)
    new.deploy(source(min(2, new.layout.workers)))
    restored(new)


@scenario("deploying first and restoring after works too, without touching the old change log", lambda layout: layout.name == "pair")
def deploy_first(b):
    new = b.next
    old = {s["service"]: max(s["backups"], key=lambda x: x["created_at"])["id"] for s in new.main.api("GET", "/backups/offsite/backups")["services"]}
    new.deploy(source(min(2, new.layout.workers)))
    reachable(new)
    psql(new, "create table fresh(v int)")
    pause(90)
    for name, id in old.items():
        where = new.where(name)[0] if name == "files" else new.writer(name)
        where.api("POST", "/backups/offsite/restore", {"service": name, "id": id}, want=202)
    restored(new)


def restored(new):
    until("the app to see its data", lambda: "in the backup" in psql(new, "select v from t"), 180)
    until("the volume to be back", lambda: new.where("files")[0].inside("files", "cat /data/x") == "safe", 120)
    until("MySQL to be back with its new password", lambda: "in the backup" in books(new, "select v from t"), 180)
    if new.layout.workers > 1:
        new.replicating("main")


@scenario("the database goes to the second before the loss")
def to_the_second(b):
    new = b.next
    pause(90)
    writer = new.writer("main")
    writer.api("POST", "/backups/offsite/restore", {"service": "main", "at": b.moment}, want=202)
    until("the later change to be back, without the last one",
          lambda: rows(psql(new, "select v from t")), 240)
    if new.layout.workers > 1:
        new.replicating("main")
    new.writer("books").api("POST", "/backups/offsite/restore", {"service": "books", "at": b.moment}, want=202)
    until("the same for MySQL", lambda: rows(books(new, "select v from t")), 240)
    new.close()
