"""Redis, MySQL and the other Postgres versions."""

from bed import check, until
from suites._shared import RELEASES, client, pause, psql, suite

LAYOUTS = ["single", "pair"]
scenarios, scenario = suite()

many = lambda layout: layout.workers > 1


def copies(bed):
    return min(2, bed.layout.workers)


def database(bed, name, engine, version):
    return f'\n[databases.{name}]\nengine = "{engine}"\nversion = "{version}"\ncopies = {copies(bed)}\nmemory = "700m"\n'


def round_trip(bed, name, write, read, want):
    home = lambda: bed.where("client")[0]
    until("the database to take a write", lambda: home().inside("client", write) is not None, 120)
    check(want in home().inside("client", read), "the write isn't there")
    if copies(bed) > 1:
        until("two copies", lambda: len(bed.where(name)) == 2, 180)
    writer = bed.writer(name)
    writer.api("POST", f"/services/{name}/backups")
    saved = [b for b in writer.api("GET", "/backups") if b["service"] == name and b["kind"] == "manual"]
    check(saved, "there's no backup")
    return writer, saved[0]["id"], home


REDIS = 'redis-cli -u "$REDIS_URL" --no-auth-warning '


@scenario("Redis keeps, restores and replicates")
def redis(bed):
    bed.deploy(database(bed, "sessions", "redis", "8") + client(image=RELEASES["redis", "8"], extra='databases = ["sessions"]'))
    writer, backup, home = round_trip(bed, "sessions", REDIS + "set a 1", REDIS + "get a", "1")
    home().inside("client", REDIS + "set a 2")
    writer.api("POST", f"/services/sessions/backups/{backup}/restore")
    until("the backup to be back", lambda: home().inside("client", REDIS + "get a") == "1", 90)
    failover(bed, "sessions", REDIS + "get a", "1", REDIS + "set b 1")


MYSQL = 'MYSQL_PWD="$MYSQL_PASSWORD" mysql -h "$MYSQL_HOST" -u "$MYSQL_USER" "$MYSQL_DATABASE" -N -e '


@scenario("MySQL keeps, restores and replicates")
def mysql(bed):
    bed.deploy(database(bed, "books", "mysql", "8.4") + client(image=RELEASES["mysql", "8.4"], extra='databases = { books = "shop" }'), seconds=600)
    writer, backup, home = round_trip(bed, "books", MYSQL + '"create table if not exists t(id int primary key); replace into t values (7)"', MYSQL + '"select id from t"', "7")
    home().inside("client", MYSQL + '"delete from t"')
    writer.api("POST", f"/services/books/backups/{backup}/restore", timeout=300)
    until("the backup to be back", lambda: home().inside("client", MYSQL + '"select id from t"') == "7", 120)
    failover(bed, "books", MYSQL + '"select id from t"', "7", MYSQL + '"replace into t values (8)"')


@scenario("Redis and MySQL connections are encrypted when asked")
def encrypted(bed):
    secure = lambda name, engine, version: database(bed, name, engine, version) + "tls = true\n"
    bed.deploy(
        secure("sessions", "redis", "8") + secure("books", "mysql", "8.4")
        + client("cache-user", image=RELEASES["redis", "8"], extra='databases = ["sessions"]')
        + client(image=RELEASES["mysql", "8.4"], extra='databases = { books = "shop" }'), seconds=600)
    inside = lambda name, script: bed.where(name)[0].inside(name, script, check=False)
    safe = REDIS + '--cacert "$REDIS_CA" '
    until("Redis to take a write over TLS", lambda: "OK" in inside("cache-user", safe + "set a 1"), 120)
    check("rediss://" in inside("cache-user", "echo $REDIS_URL"), "the address isn't a TLS one")
    check("1" not in inside("cache-user", REDIS + "get a"), "it answered without the certificate authority being known")
    verified = MYSQL.replace("mysql -h", 'mysql --ssl-mode="$MYSQL_SSL_MODE" --ssl-ca="$MYSQL_SSL_CA" -h')
    until("MySQL to answer over TLS", lambda: "TLS" in inside("client", verified + "\"show status like 'Ssl_cipher'\"")
          or "ECDHE" in inside("client", verified + "\"show status like 'Ssl_cipher'\""), 120)


ROOT = 'mysql -h 127.0.0.1 -uroot -p"$MYSQL_ROOT_PASSWORD" -N -e '


@scenario("a new MySQL root password reaches the data, and the old one stops working")
def new_root(bed):
    writer = bed.writer("books")
    old = writer.inside("books", 'echo "$MYSQL_ROOT_PASSWORD"')
    bed.main.api("PUT", "/deploy/services/books/secrets/ROOT_PASSWORD", {"value": "it's a \\ new one"}, bed.token)
    until("every copy to restart with it", lambda: all(s.inside("books", 'echo "$MYSQL_ROOT_PASSWORD"') == "it's a \\ new one" for s in bed.where("books")), 240)
    until("it to work", lambda: bed.writer("books").inside("books", ROOT + '"select id from shop.t limit 1"'), 60)
    until("the old one to stop", lambda: "denied" in bed.writer("books").inside("books", f"mysql -h 127.0.0.1 -uroot -p'{old}' -e 'select 1' 2>&1 || true"), 30)
    if copies(bed) > 1:
        bed.writer("books").inside("books", ROOT + '"replace into shop.t values (99)"')
        until("the standby to follow", lambda: "99" in bed.standby("books").inside("books", ROOT + '"select id from shop.t"'), 240)


def failover(bed, name, read, want, write):
    if not bed.layout.fails_over:
        return
    until("two copies", lambda: len(bed.where(name)) == 2, 180)
    writer = bed.writer(name)
    until("both to hold the same", lambda: {s.api("GET", f"/services/{name}/database")["stats"]["generation"] for s in bed.where(name)} == {writer.api("GET", f"/services/{name}/database")["stats"]["generation"]}, 180)
    pause(10)
    other = next(s for s in bed.workers if s is not writer)
    other.admin()
    writer.stop(kill=True)
    until("the other server to take over", lambda: bed.writer(name, other) is other, 90)
    until("the service to run there", lambda: other.containers("client"), 180)
    until("the data to be there", lambda: want in other.inside("client", read), 60)
    until("writes to work", lambda: other.inside("client", write) is not None, 60)
    writer.start()
    until("every server to be up", lambda: all(m["health"] == "up" for m in bed.members()), 120)


@scenario("raising the version upgrades a Postgres database, with its places and vectors")
def upgraded(bed):
    def source(version, extra="postgis = true"):
        return database(bed, "places", "postgres", version) + extra + client(image=RELEASES["postgres", "19"], extra='databases = { places = "shop" }')
    found = lambda: psql(bed, "select string_agg(name, ',' order by spot <-> '[1,0,0]') from places where st_dwithin(at, st_makepoint(4, 52), 1)", check=False)
    bed.deploy(source("17"), seconds=600)
    until("the service to reach its database", lambda: psql(bed, "select 1") == "1", 60)
    psql(bed, "create extension postgis; create extension vector; create table places(id serial, name text, at geometry, spot vector(3)); "
              "insert into places(name, at, spot) values ('near', st_makepoint(4, 52), '[1,0,1]'), ('next', st_makepoint(4, 52), '[9,9,9]'), ('far', st_makepoint(80, 1), '[1,0,0]')")
    check(found() == "near,next", f"the search found {found()}")
    for version in ("18", "19"):
        bed.deploy(source(version), seconds=600)
        until(f"the service to reach version {version}", lambda: psql(bed, "show server_version", check=False).startswith(version), 120)
        check(found() == "near,next", f"after the upgrade to {version}, the search found {found()}")
        psql(bed, f"insert into places(name) values ('since {version}')")
        if copies(bed) > 1:
            bed.replicating("places")
            count = lambda: bed.standby("places").sql("places", "select count(*) from places", inside="shop")
            until("the standby to have the same rows", lambda: count() == psql(bed, "select count(*) from places"), 60)
    writer = bed.writer("places")
    kept = [b for b in writer.api("GET", "/backups") if b["service"] == "places" and b["kind"] != "manual"]
    check(kept, "it upgraded without making a backup")
    release = bed.deploy(source("19", extra=""), wait=False)
    until("taking PostGIS away to be refused", lambda: "PostGIS" in str(bed.release(release["id"])["error"]), 120)
    check(found() == "near,next", "the database stopped working")
    bed.deploy(source("19"))


def older(version):
    def body(bed):
        bed.deploy(database(bed, f"pg{version}", "postgres", version) + client(image=RELEASES["postgres", version], extra=f'databases = {{ pg{version} = "shop" }}'))
        out = until("the service to reach its database", lambda: psql(bed, "show server_version"), 60)
        check(out.startswith(version), f"it's version {out}")
        if copies(bed) > 1:
            bed.replicating(f"pg{version}")
    return body


for version in ("17", "19"):
    scenario(f"Postgres {version} deploys and replicates")(older(version))
