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

Pin `version`. If you don't, a newer default could be refused by the files you already have. Moving to a new major version needs a dump and a restore.

## A standby

With `copies = 2`, a second server keeps a live copy. If the one taking writes goes offline, the standby takes over in about eight seconds, and services reconnect to it by themselves. You need [three servers](clusters.md) for this, though one can be a witness.

![A service writes to the main copy on nova, which sends every change to the standby on luna](../images/standby.webp)

Normally, a write counts as soon as the main copy has it. If that server dies in the same instant, the last moment of changes may not have reached the standby. They're kept in a backup on the old server, but they won't be in the live copy.

If you can't accept that, set `synchronous = true` on a Postgres database. Each write then waits for the standby as well. It costs a little speed. If the standby itself is down, writes stop waiting for it, so the database stays available.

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

## Vectors

Postgres databases have [pgvector](https://github.com/pgvector/pgvector) for storing embeddings and searching them. Turn it on from your app or a migration:

```sql
create extension vector;
```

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

## Moving in from somewhere else

You can bring over a Postgres database from another server [with almost no downtime](moving-postgres.md).
