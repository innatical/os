"""Postgres with two standbys: losing servers never loses a saved write."""

from bed import check, until
from suites._shared import POSTGRES, client, pause, psql, settled, suite

LAYOUTS = ["five"]
scenarios, scenario = suite()

HOLDERS = ("one", "two", "three")
WITH = "four"


def source(bed):
    on = ", ".join(f'"{bed.servers[name].hostname}"' for name in HOLDERS)
    return f"""
[databases.main]
engine = "postgres"
version = "18"
copies = 3
synchronous = true
on = [{on}]
""" + client(image=POSTGRES, extra=f'on = "{bed.servers[WITH].hostname}"\ndatabases = {{ main = "shop" }}')


def via(bed):
    return bed.servers[WITH]


def standbys(bed, writer):
    return [bed.servers[name] for name in HOLDERS if bed.servers[name] is not writer]


def follows(server):
    return server.sql("main", "select status from pg_stat_wal_receiver", check=False) == "streaming"


def all_follow(bed):
    settled(bed, copies=3)
    until("both standbys to follow", lambda: all(follows(s) for s in standbys(bed, bed.writer("main", via(bed)))), 240)


def write(bed, note):
    psql(bed, f"insert into notes values ('{note}')", via=via(bed))


def written(bed):
    return psql(bed, "select string_agg(note, ',' order by note) from notes", via=via(bed), check=False)


def back(bed, *servers):
    for server in servers:
        server.start()
    until("every server to be up", lambda: all(m["health"] == "up" for m in bed.members(via(bed))), 180)
    all_follow(bed)


@scenario("both standbys follow, and reads are shared between them")
def begin(bed):
    bed.deploy(source(bed))
    via(bed).admin()
    all_follow(bed)
    psql(bed, "create table notes(note text primary key)")
    write(bed, "a")
    where = 'psql "$DATABASE_READ_URL" -AtqXc "select current_setting(\'primary_slot_name\')"'
    seen = {via(bed).inside("client", where) for _ in range(8)}
    check(len(seen) == 2 and "" not in seen, f"reads went to {seen}")


@scenario("the writer's server is killed, one standby takes over and the other follows it")
def takeover(bed):
    writer = bed.writer("main", via(bed))
    left = standbys(bed, writer)
    write(bed, "b")
    writer.stop(kill=True)
    until("a standby to take over", lambda: bed.writer("main", via(bed)) in left, 60)
    after = bed.writer("main", via(bed))
    other = next(s for s in left if s is not after)
    until("the last write to be there", lambda: written(bed) == "a,b", 60)
    write(bed, "c")
    until("the other standby to follow", lambda: other.sql("main", "select count(*) from notes", inside="shop", check=False) == "3", 180)
    back(bed, writer)
    check(written(bed) == "a,b,c", "a write was lost")


@scenario("nothing takes over while the only copy of the last write may be offline")
def waits(bed):
    writer = bed.writer("main", via(bed))
    ahead, behind = standbys(bed, writer)
    behind.sh("docker pause $(docker ps -q --filter label=com.docker.compose.project=innos-main)")
    write(bed, "d")
    writer.stop(kill=True)
    ahead.stop(kill=True)
    behind.sh("docker unpause $(docker ps -aq --filter label=com.docker.compose.project=innos-main)")
    pause(60)
    check(bed.writer("main", via(bed)) is writer, "a copy without the last write took over")
    until("an alert that says so", lambda: any("waiting for another copy" in a["title"] for a in bed.alerts(via(bed))), 60)
    ahead.start()
    # The paused copy can still find the write in its connection's buffer, and then either may take over.
    until("a standby to take over once both answer", lambda: bed.writer("main", via(bed)) in (ahead, behind), 180)
    until("the last write to be there", lambda: written(bed) == "a,b,c,d", 90)
    back(bed, writer)


@scenario("someone can choose to go on without the missing copies")
def chosen(bed):
    writer = bed.writer("main", via(bed))
    gone, left = standbys(bed, writer)
    writer.stop(kill=True)
    gone.stop(kill=True)
    pause(40)
    check(bed.writer("main", via(bed)) is writer, "it took over by itself")
    via(bed).api("POST", "/deploy/move-now", {"service": "main"})
    until("the copy that's left to take over", lambda: bed.writer("main", via(bed)) is left, 60)
    until("writes to work", lambda: psql(bed, "insert into notes values ('e') on conflict do nothing returning 1", via=via(bed), check=False).startswith("1"), 90)
    back(bed, writer, gone)
