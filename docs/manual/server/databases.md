# Databases

Add a database to the [deploy file](deploys.md) and list it in the services that use it:

```toml
[databases.main]
engine = "postgres"
version = "18"
copies = 2

[services.api]
image = "ghcr.io/acme/api:1.4"
port = 3000
databases = { main = "shop" }
```

The engine is `postgres`, `mysql` or `redis`. The service gets a `DATABASE_URL` with everything in it, including a password that you never have to see. Here it points at a database called `shop` inside `main`, which is made for it.

Pin `version`. If you don't, a newer default could be refused by the files you already have.
## A standby

With `copies = 2`, a second server keeps a live copy. If the one taking writes goes offline, the standby takes over in about eight seconds, and services reconnect to it by themselves. You need [three servers](clusters.md) for this, though one can be a witness.

![A service writes to the main copy on nova, which sends every change to the standby on luna](../images/standby.webp)

Normally, a write counts as soon as the main copy has it. If that server dies in the same instant, the last moment of changes may not have reached the standby. They're kept in a backup on the old server, but they won't be in the live copy.

If you can't accept that, set `synchronous = true` on a Postgres database. Each write then waits for the standby as well. It costs a little speed. If the standby itself is down, writes stop waiting for it, so the database stays available.

With `copies = 3`, Postgres keeps two standbys on two other servers, so there's still a spare after one takes over. Reads are shared between them. With `synchronous = true`, a write waits for either one. If the server taking writes and a standby go offline together, the other standby may not have your latest writes. innaticalOS then waits and alerts you instead of losing them. To go on without them, open the database in Deploy and choose to move it now.

### Reading from the standby

Services that use a Postgres database also get a `DATABASE_READ_URL`. It goes to the standby at `main-read.innos`, so heavy reads like reports don't slow down your writes.

- **Reads can be slightly behind**, usually by less than a second. If something has to see what it just wrote, read it with `DATABASE_URL`.
- Writes there are refused.
- If there's no standby, or it's more than 30 seconds behind, new connections go to the main copy instead. That one does accept writes, so only use this address for reading.
- When the standby takes over or stops following, its read connections are closed and your app has to reconnect.

If a service uses several databases, each has its own, like `MAIN_READ_URL` for `main`. A service that was already running gets these the next time it's updated. MySQL and Redis don't have them.

### Why there are never two writers

The server taking writes holds a five-second lease, which it renews every second through the cluster. If it loses touch, its lease runs out, and it stops accepting anything within those five seconds. The standby waits until two seconds after that before it starts. The old copy has always stopped before the new one begins, so they never both accept writes. Apps that connect in between wait for up to 30 seconds instead of failing.

## Limits and tuning

`memory` and `cpus` cap what each copy can use. Without them, a database can take the whole server, so set them if it shares one.

```toml
[databases.main]
engine = "postgres"
version = "18"
memory = "4g"
cpus = 2
settings = { shared_buffers = "1GB", work_mem = "16MB" }
```

`settings` is for Postgres only.

## Sharing connections

Postgres allows 100 connections unless you change it, and a service with many copies can use them all up. Add a pool, and many clients share a few connections:

```toml
[databases.main]
engine = "postgres"
version = "18"
pool = true
```

Services that use the database then also get a `DATABASE_POOL_URL`. If a service uses several databases, each has its own, like `MAIN_POOL_URL` for `main`.

- Each login gets up to 20 connections to each database it opens. Use `pool = { size = 40 }` for more.
- A connection is only yours for one transaction. Anything that has to last longer, like `LISTEN`, advisory locks or `SET`, needs `DATABASE_URL`.
- Run migrations with `DATABASE_URL` too.

Turning the pool on or off restarts the database.

## Vectors

Postgres databases have [pgvector](https://github.com/pgvector/pgvector) for storing embeddings and searching them. Turn it on from your app or a migration:

```sql
create extension vector;
```

## Maps and places

Set `postgis = true` for [PostGIS](https://postgis.net), then turn it on from your app or a migration:

```sql
create extension postgis;
```

You can't remove `postgis` again while a database still uses it.

## Upgrading Postgres

To move to a newer major version, change `version` and deploy. innaticalOS makes a backup, stops the database, and copies its data into the new version. The standby is made again afterwards.

- **The database can't be used while its data is copied.** Large databases take longer, so pick a quiet moment.
- The server needs enough free space for a second copy of the data. The old one is deleted a day later.
- If the upgrade fails, the old version starts again with everything it had.
- You can't go back to the old version once the new one has started.
- A backup from before the upgrade can still be restored. The database is then upgraded again.

Try it on a copy first if your app uses extensions or depends on a certain version.

## Looking inside

Open a database in Deploy to see its size, its connections and how far behind the standby is. You can run queries there too. They're read-only until you turn on **Allow changes**, and they run on the standby when there is one, so a slow query won't hold up your service.

![A database in Deploy, with its size, its connections and a standby that's 0.1 seconds behind](../images/server-database.webp)

From your computer:

```sh
inn os db query main "select count(*) from users"
```

## Giving out less access

A reporting tool shouldn't be able to change anything, or read password hashes:

```toml
[services.reports]
background = true
image = "ghcr.io/acme/reports:3"

[services.reports.databases.main]
name = "shop"
access = "read"
hide = ["sessions"]
hide_columns = { users = ["password_hash"] }
connections = 5
statement_timeout = "30s"
```

| Setting | What it does |
| --- | --- |
| `name` | The database inside `main` |
| `access` | `"read"` for a login that can't write |
| `hide` | Tables it can't read |
| `hide_columns` | Columns it can't read in tables it otherwise can |
| `connections` | How many connections it can have open at once |
| `statement_timeout` | Stops any query that runs longer |

Hiding needs Postgres and `access = "read"`. Write a table in another schema like `"billing.invoices"`. A hidden table stays hidden even if a migration drops it and creates it again. New tables become readable within ten minutes. Watch out for views, because one that reads a hidden table still shows what's in it, so hide those too.

The same options work for a database's own `logins`, which are for people and tools outside the cluster. [Tailscale](tailscale.md) shows how to reach them.

## Encryption

Connections to Postgres are encrypted, and services check that they're talking to the right server. Most drivers need no changes, because `DATABASE_URL` says how, and the certificate authority is at `/etc/innos/ca.crt`. If an old client can't manage it, set `tls = false` on the database.

Redis and MySQL do the same with `tls = true`, which is off unless you ask for it because more of their drivers need setting up:

- `REDIS_URL` starts with `rediss://` and uses port 6380. Point your driver at the certificate authority in `REDIS_CA`, or it won't trust the connection.
- MySQL's `DATABASE_URL` ends with `ssl-mode` and `ssl-ca`, the way MySQL writes them. For drivers that expect something else, build the connection from `MYSQL_SSL_CA` and the other `MYSQL_` settings.

## Moving in from somewhere else

You can bring over a Postgres database from another server [with almost no downtime](moving-postgres.md).
