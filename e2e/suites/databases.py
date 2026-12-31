"""Postgres in the deploy file: access, settings, replication and takeovers."""

import re

from bed import check, docker, until
from suites._shared import POSTGRES, client, pause, psql, reachable, settled, suite, watch

OUTSIDE = "postgres:18.7-trixie@sha256:64c8b0d31e4ab6ea665e8426ea406a94bf52de3c05b3a4a8bf713704eefa9328"
LAYOUTS = ["single", "two", "pair", "three"]
scenarios, scenario = suite()

many = lambda layout: layout.workers > 1
takes_over = lambda layout: layout.fails_over


def database(copies, extra="", version="18"):
    return f"""
[databases.main]
engine = "postgres"
version = "{version}"
copies = {copies}
{'synchronous = true' if copies > 1 else ''}
{extra}
"""


def app(extra='databases = { main = "shop" }', name="client"):
    return client(name, image=POSTGRES, extra=extra)


def copies(bed):
    return min(2, bed.layout.workers)


def full(bed):
    reports = '''databases = { main = { name = "shop", access = "read", hide = ["sessions"], hide_columns = { users = ["password_hash"] }, connections = 2, statement_timeout = "2s" } }'''
    return database(copies(bed), extra='''memory = "512m"
cpus = 1.5
pool = { size = 5 }
settings = { work_mem = "7MB", max_connections = 60 }
logins = { analyst = { name = "shop", access = "read", hide = ["sessions"] } }''') + app() + app(reports, "reports") + client("stranger", image=POSTGRES)


@scenario("a new database deploys without raising any alert")
def deploys(bed):
    bed.deploy(database(copies(bed)) + app())
    settled(bed, copies=copies(bed))
    reachable(bed)
    for server in bed.where("main"):
        every = server.sh(f"docker inspect -f '{{{{.Config.Healthcheck.Interval}}}}' {server.containers('main')[0]}")
        check(every == "30s", f"a running database is checked every {every} on {server.name}")
    pause(10)
    raised = [a["title"] for a in bed.main.api("GET", "/alerts")["alerts"]]
    check(not raised, f"it raised {raised}")
    psql(bed, "create table users(id int primary key, name text, password_hash text); create table sessions(id int); insert into users values (1, 'ada', 'x')")
    bed.deploy(full(bed))
    settled(bed, copies=copies(bed))


@scenario("connections are encrypted and checked, with a post-quantum key exchange")
def encrypted(bed):
    where = bed.where("client")[0]
    info = where.inside("client", 'psql "$DATABASE_URL" -X -c "\\conninfo"')
    check("TLSv1.3" in info, f"the connection isn't encrypted: {info}")
    peek = where.inside("client", "echo | openssl s_client -starttls postgres -connect main.innos:5432 -groups X25519MLKEM768 -CAfile /etc/innos/ca.crt -verify_return_error 2>&1 | grep -E 'group|Verify return'", check=False)
    check("X25519MLKEM768" in peek and "Verify return code: 0" in peek, f"openssl says {peek}")
    wrong = psql(bed, "select 1", url="host=main.innos sslmode=verify-full sslrootcert=/etc/ssl/certs/ca-certificates.crt", check=False)
    check(wrong != "1", "a client with another authority connected")


@scenario("settings and limits apply")
def settings(bed):
    check(psql(bed, "show work_mem") == "7MB" and psql(bed, "show max_connections") == "60", "settings are missing")
    where = bed.where("main")[0]
    spec = where.sh("docker inspect " + where.containers("main")[0])
    check('"Memory": 536870912' in spec and '"NanoCpus": 1500000000' in spec, "limits are missing")


@scenario("many clients share a few connections through the pool")
def pooled(bed):
    ask = lambda query, **more: psql(bed, query, url="$DATABASE_POOL_URL", **more)
    until("the pool to answer", lambda: ask("select name from users", check=False) == "ada", 60)
    where = bed.where("client")[0]
    where.inside("client", '(for i in $(seq 40); do psql "$DATABASE_POOL_URL" -Atqc "select pg_sleep(2)" & done; wait) > /tmp/pooled 2>&1 &')
    pause(1)
    busy = int(bed.writer("main").sql("main", "select count(*) from pg_stat_activity where usename = 'client' and query like '%pg_sleep(2)%'"))
    check(1 <= busy <= 5, f"40 clients used {busy} connections")
    wrong = where.inside("client", 'psql "$(echo "$DATABASE_POOL_URL" | sed s/client:/client:x/)" -Atqc "select 1"', check=False)
    check(wrong.strip() != "1", "a wrong password got in")


@scenario("a read-only login can read, and only what it may")
def read_only(bed):
    ask = lambda query: psql(bed, query, "reports", check=False)
    until("the read-only login to see the table", lambda: ask("select name from users") == "ada", 90)
    check(ask("select password_hash from users") == "", "it read a hidden column")
    check(ask("select count(*) from sessions") == "", "it read a hidden table")
    check(ask("insert into users values (2, 'eve', '')") == "", "it wrote")
    ask("set default_transaction_read_only = off; insert into users values (2, 'eve', '')")
    check(psql(bed, "select count(*) from users") == "1", "something was written")
    check(ask("select 'late' from pg_sleep(4)") == "", "it ran past its timeout")
    psql(bed, "drop table sessions; create table sessions(id int)")
    pause(3)
    check(ask("select count(*) from sessions") == "", "a recreated table isn't hidden")


@scenario("a service that isn't listed can't reach the database")
def stranger(bed):
    out = bed.where("stranger")[0].inside("stranger", "pg_isready -h main.innos -t 5", check=False)
    check("accepting" not in out, f"it answered {out}")


@scenario("a login of the database's own works from its URL")
def login(bed):
    found = bed.main.api("GET", "/deploy/databases/main/logins/analyst", token=bed.token)
    check(found["access"] == "read" and "BEGIN CERTIFICATE" in found["ca"], f"the login is {found}")
    bed.main.api("GET", "/deploy/databases/main/logins/nobody", token=bed.token, want=404)


@scenario("another major version or engine is refused")
def other_version(bed):
    for source in (database(copies(bed), version="17"), '[databases.main]\nengine = "redis"\n'):
        reply = bed.main.request("PUT", "/api/dev/deploy", {"source": source + app()}, bed.token)
        if reply.status == 200:
            until("it to be refused", lambda: bed.view()["history"][0]["status"] == "failed", 60)
            check(bed.view()["history"][0]["error"], "the release doesn't say why it failed")
        check(all("18" in s.sh("docker ps --format '{{.Names}} {{.Image}}' | grep innos-main-db") for s in bed.where("main")), "the container was replaced")
    check(psql(bed, "select name from users") == "ada", "the data is gone")
    bed.deploy(full(bed))


NEAREST = "select name from places order by spot <-> '[1,0,0]' limit 1"


@scenario("a service can store vectors and search them")
def vectors(bed):
    psql(bed, "create extension if not exists vector; create table if not exists places(name text, spot vector(3)); "
              "create index on places using hnsw (spot vector_l2_ops); insert into places values ('near', '[1,0,1]'), ('far', '[9,9,9]')")
    check(psql(bed, NEAREST) == "near", "the search found the wrong row")
    if copies(bed) > 1:
        until("the standby to search too", lambda: bed.standby("main").sql("main", NEAREST, inside="shop") == "near", 30)


@scenario("both copies hold the same data", many)
def replicates(bed):
    settled(bed)
    psql(bed, "insert into users values (3, 'grace', '')")
    until("the standby to have it", lambda: bed.standby("main").sql("main", "select count(*) from users where id = 3", inside="shop") == "1", 30)
    check(bed.standby("main").sql("main", "select pg_is_in_recovery()") == "t", "the standby takes writes")
    check(bed.writer("main").sql("main", "select sync_state from pg_stat_replication") == "sync", "it isn't synchronous")


def read(bed, query, check=True):
    return psql(bed, query, url="$DATABASE_READ_URL", check=check)


@scenario("reads go to the standby, which refuses writes", many)
def reads(bed):
    settled(bed)
    until("reads to reach the standby", lambda: read(bed, "select pg_is_in_recovery()", check=False) == "t", 30)
    check(psql(bed, "select pg_is_in_recovery()") == "f", "writes don't reach the writer")
    read(bed, "insert into users values (9, 'eve', '')", check=False)
    read(bed, "set default_transaction_read_only = off; insert into users values (9, 'eve', '')", check=False)
    check(psql(bed, "select count(*) from users where id = 9") == "0", "something was written through the read address")
    out = bed.where("stranger")[0].inside("stranger", "pg_isready -h main-read.innos -t 5", check=False)
    check("accepting" not in out, f"a service that isn't listed got {out}")
    standby = bed.standby("main")
    standby.sql("main", "select pg_wal_replay_pause()")
    try:
        psql(bed, "update users set name = name")
        until("reads to go to the writer while the standby is behind", lambda: read(bed, "select pg_is_in_recovery()", check=False) == "f", 90)
    finally:
        standby.sql("main", "select pg_wal_replay_resume()")
    until("reads to go back to the standby", lambda: read(bed, "select pg_is_in_recovery()", check=False) == "t", 60)


@scenario("with one copy, reads go to it", lambda layout: layout.workers == 1)
def reads_alone(bed):
    check(read(bed, "select pg_is_in_recovery()") == "f", "reads don't work without a standby")


@scenario("a read connection never lives on into a writer", many)
def reads_closed(bed):
    settled(bed)
    after = bed.standby("main")
    until("reads to reach the standby", lambda: read(bed, "select pg_is_in_recovery()", check=False) == "t", 30)
    where = bed.where("client")[0]
    held = "(echo 'select pg_is_in_recovery();'; sleep 45; echo \"insert into users values (99, 'late', '');\") | psql \"$DATABASE_READ_URL\" -AtqX > /tmp/held 2>&1; echo closed >> /tmp/held"
    where.inside("client", f"nohup sh -c '{held.replace(chr(39), chr(39) + chr(92) + chr(39) + chr(39))}' > /dev/null 2>&1 &")
    until("the connection to open", lambda: where.inside("client", "cat /tmp/held", check=False).startswith("t"), 20)
    bed.main.api("POST", "/deploy/databases/main/switch", {"server": bed.id(after.name)})
    until("the writer to change", lambda: bed.writer("main") is after, 60)
    until("the connection to end", lambda: "closed" in where.inside("client", "cat /tmp/held"), 60)
    check(psql(bed, "select count(*) from users where id = 99") == "0", "a read connection wrote after the takeover")
    settled(bed)


def ledger(bed, seconds):
    psql(bed, "create table if not exists ledger(id serial primary key)")
    seen = watch(bed, "client", 'psql "$DATABASE_URL" -AtqX -c "insert into ledger default values returning id"', seconds)
    seen.seconds = seconds
    return seen


def none_lost(bed, seen, limit, via=None):
    rows = [line.split(" ", 1) for line in seen()]
    saved = [(int(at), int(id)) for at, id in rows if id.isdigit()]
    check(len(saved) > 5, f"hardly anything was written: {rows[-5:]}")
    have = {int(i) for i in psql(bed, "select id from ledger", via=via).split()}
    lost = [id for _, id in saved if id not in have]
    check(not lost, f"{len(lost)} of {len(saved)} saved writes were lost: {lost[:10]}")
    now = int(bed.where("client")[0].inside("client", "date +%s"))
    times = [at for at, _ in saved]
    times.append(max(times[-1], min(now, int(rows[0][0]) + seen.seconds)))
    gap = max(b - a for a, b in zip(times, times[1:]))
    bed.measure("seconds without a saved write", gap)
    bed.measure("rows saved", len(saved))
    check(gap <= limit, f"writes stopped for {gap}s, more than {limit}s")


@scenario("a restore reaches the standby, and can't be done on the standby", many)
def restored(bed):
    settled(bed)
    psql(bed, "create table kept(v int); insert into kept values (1)")
    writer, standby = bed.writer("main"), bed.standby("main")
    writer.api("POST", "/services/main/backups")
    id = max(int(b["id"]) for b in writer.api("GET", "/backups") if b["service"] == "main" and b["kind"] == "manual")
    psql(bed, "update kept set v = 2")
    until("the standby to have it", lambda: standby.sql("main", "select v from kept", inside="shop") == "2", 30)
    reply = standby.request("POST", f"/api/services/main/backups/{id}/restore", token=standby.admin())
    check(reply.status == 409 and writer.name in reply.text, f"restoring on the standby answered {reply}")
    writer.api("POST", f"/services/main/backups/{id}/restore")
    until("the app to see it", lambda: psql(bed, "select v from kept") == "1", 60)
    check(psql(bed, NEAREST) == "near", "vectors didn't come back")
    until("the standby to have it too", lambda: standby.sql("main", "select v from kept", inside="shop") == "1", 120)
    bed.replicating("main")
    psql(bed, "update kept set v = 3")
    until("the standby to follow again", lambda: standby.sql("main", "select v from kept", inside="shop") == "3", 30)


@scenario("switching the writer on purpose loses nothing", many)
def switch(bed):
    settled(bed)
    before, after = bed.writer("main"), bed.standby("main")
    seen = ledger(bed, 40)
    pause(4)
    bed.main.api("POST", "/deploy/databases/main/switch", {"server": bed.id(after.name)})
    until("the writer to change", lambda: bed.writer("main") is after, 60)
    pause(20)
    none_lost(bed, seen, 20)
    settled(bed)
    check(bed.standby("main") is before, "the old writer isn't following")


def survivor(bed, name):
    return next(s for s in bed.workers if s.name != name)


@scenario("the writer's server is killed, a standby takes over and nothing saved is lost", takes_over)
def writer_killed(bed):
    settled(bed)
    writer = bed.writer("main")
    standby = bed.standby("main")
    standby.admin()
    bed.deploy(full(bed).replace('[services.client]', f'[services.client]\non = "{standby.hostname}"'))
    settled(bed)
    seen = ledger(bed, 60)
    pause(5)
    writer.stop(kill=True)
    until("the standby to take over", lambda: bed.writer("main", standby) is standby, 60)
    pause(25)
    none_lost(bed, seen, 45, via=standby)
    check(standby.sql("main", NEAREST, inside="shop") == "near", "vectors can't be searched after the takeover")
    writer.start()
    log = lambda: docker("logs", "--since", "10m", writer.container)
    said = lambda: [line for line in (log().stdout + log().stderr).splitlines() if "started after the restart" in line and "main" in line]
    until("the old writer to start or be removed", lambda: said() or not writer.containers("main", all=True), 90)
    if said():
        check("read_only=true" in re.sub(r"\x1b\[[0-9;]*m", "", said()[0]), f"the old writer started open for writing: {said()[0]}")
    else:
        check(writer.started("main") == 0, "the old writer started before it was removed")
    until("every server to be up", lambda: all(m["health"] == "up" for m in bed.members()), 120)
    settled(bed)
    check(bed.writer("main") is standby, "the old writer took over again")
    until("the old writer to follow or be gone", lambda: writer not in bed.where("main") or writer.sql("main", "select pg_is_in_recovery()") == "t", 120)


@scenario("a writer that's cut off stops taking writes before the other starts", takes_over)
def writer_cut_off(bed):
    settled(bed)
    writer, standby = bed.writer("main"), bed.standby("main")
    standby.admin()
    writer.cut()
    try:
        # A copy made while a server was away may still be there too, and then either may take over.
        until("a standby to take over", lambda: bed.writer("main", standby) is not writer, 60)
        out = writer.sh("timeout 10 docker exec $(docker ps -aq --filter label=com.docker.compose.project=innos-main) "
                        "psql -U app -d shop -h /var/run/postgresql -AtXc \"insert into ledger default values returning 'wrote'\"", check=False)
        check("wrote" not in out, "both sides took writes at once")
    finally:
        writer.join()
        writer.find_port()
    until("every server to be up", lambda: all(m["health"] == "up" for m in bed.members(standby)), 120)
    settled(bed)


@scenario("with two servers nothing takes over, and the database comes back with its server", lambda layout: layout.name == "two")
def two_servers(bed):
    settled(bed)
    psql(bed, "create table if not exists ledger(id serial primary key)")
    leader = bed.servers[bed.leader()]
    if bed.writer("main") is not leader:
        bed.main.api("POST", "/deploy/databases/main/switch", {"server": bed.id(leader.name)})
        until("the leader to take the writes", lambda: bed.writer("main") is leader, 60)
        settled(bed)
    writer, standby = leader, bed.standby("main")
    standby.admin()
    writer.stop(kill=True)
    pause(25)
    wrote = standby.sql("main", "select pg_is_in_recovery()")
    check(wrote == "t", "a standby took over without a majority, which risks two writers")
    writer.start()
    until("both servers to be up", lambda: all(m["health"] == "up" for m in bed.members()), 120)
    settled(bed)
    until("writes to work", lambda: psql(bed, "insert into ledger default values returning 'ok'").startswith("ok"), 90)
    writers = [s for s in bed.workers if s.sql("main", "select pg_is_in_recovery()") == "f"]
    check(len(writers) == 1, f"{len(writers)} copies take writes")


@scenario("a new admin password reaches the data and the standby")
def new_password(bed):
    bed.main.api("PUT", "/deploy/services/main/secrets/PASSWORD", {"value": "it's a new one"}, bed.token)
    until("every copy to restart with it", lambda: all(s.inside("main", 'echo "$POSTGRES_PASSWORD"') == "it's a new one" for s in bed.where("main")), 240)
    login = 'PGPASSWORD="$POSTGRES_PASSWORD" psql -h $(hostname -i | cut -d" " -f1) -U app -Atc "select 1"'
    until("it to work", lambda: bed.writer("main").inside("main", login) == "1", 60)
    if len(bed.where("main")) > 1:
        bed.replicating("main")


@scenario("killing every server at once keeps every saved write")
def power_cut(bed):
    psql(bed, "create table if not exists ledger(id serial primary key)")
    last = psql(bed, "insert into ledger default values returning id").splitlines()[0]
    for server in bed.servers.values():
        server.stop(kill=True)
    for server in bed.servers.values():
        server.start()
    until("the database to answer", lambda: psql(bed, f"select count(*) from ledger where id = {last}") == "1", 180)
    settled(bed, copies=copies(bed))


@scenario("dropping to one copy and back to two works", many)
def fewer_copies(bed):
    source = lambda n: database(n) + app()
    bed.deploy(source(1))
    until("one copy", lambda: len(bed.where("main")) == 1, 120)
    check(psql(bed, "select name from users where id = 1") == "ada", "the data is gone")
    bed.deploy(source(2))
    settled(bed)
    until("the new copy to have the data", lambda: bed.standby("main").sql("main", "select name from users where id = 1", inside="shop") == "ada", 60)


@scenario("a move from another Postgres copies, follows and cuts over")
def import_database(bed):
    bed.deploy(database(copies(bed)) + app())
    old = bed.helper("old", "-e", "POSTGRES_PASSWORD=old", OUTSIDE,"postgres", "-c", "wal_level=logical")
    source = lambda query, inside="postgres": docker("exec", old, "psql", "-U", "postgres", "-h", "127.0.0.1", "-d", inside, "-AtXc", query).stdout.strip()
    until("the old server to start", lambda: source("select 1") == "1", 90)
    source("create database legacy")
    legacy = lambda query: source(query, "legacy")
    legacy("create table orders(id serial primary key, note text)")
    legacy("create table nokey(a int)")
    legacy("insert into orders(note) select 'n' || g from generate_series(1, 5000) g")
    writer = bed.writer("main")
    address = bed.address(old)
    start = {"database": "legacy", "from": f"postgres://postgres:old@{address}/legacy"}
    refused = writer.request("POST", "/api/services/main/database/imports", start, writer.admin())
    check(refused.status >= 400 and "nokey" in refused.text, f"a table without a key was taken: {refused}")
    legacy("drop table nokey")
    writer.api("POST", "/services/main/database/imports", start)
    until("the copy to finish", lambda: writer.sql("main", "select count(*) from orders", inside="legacy") == "5000", 90)
    legacy("insert into orders(note) values ('late')")
    until("the change to follow", lambda: writer.sql("main", "select count(*) from orders", inside="legacy") == "5001", 60)
    until("the cutover", lambda: writer.request("POST", "/api/services/main/database/imports/legacy/cutover", {}, writer.admin()).status < 300, 90)
    check(legacy("show default_transaction_read_only") == "on", "the old database still takes writes")
    check(writer.sql("main", "insert into orders(note) values ('new') returning id", inside="legacy").splitlines()[0] == "5002", "the sequence didn't move over")
