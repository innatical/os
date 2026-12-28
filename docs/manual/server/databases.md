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

This makes a database called `shop` inside `main`. The service gets a `DATABASE_URL` with everything it needs to connect, including the password.

- `engine` is `postgres`, `mysql` or `redis`.
- Always set `version`. Otherwise a newer default may refuse the files you already have.

## A standby

With `copies = 2`, a second server keeps a live copy. If the main one goes offline, the standby takes over in about eight seconds and services reconnect by themselves. You need [three servers](clusters.md), and one can be a witness.

![A service writes to the main copy on nova, which sends every change to the standby on luna](../images/standby.webp)

**A crash can lose the last moment of writes**, because a write counts as soon as the main copy has it. The old server keeps those changes in a backup, but the live copy won't have them.

For Postgres, you can change that:

| Setting | What it does |
| --- | --- |
| `synchronous = true` | Each write also waits for a standby, which is a little slower. If no standby is up, writes don't wait |
| `copies = 3` | Two standbys on two other servers, so there's still a spare after one takes over. Reads are shared between them |

If you use both and lose the main server and a standby together, the last standby may be missing your latest writes. innaticalOS then waits and alerts you. To go on without those writes, open the database in Deploy and choose to move it now.

### Reading from the standby

Services that use a Postgres database also get a `DATABASE_READ_URL`, which goes to the standby at `main-read.innos`. Use it for heavy reads like reports, so they don't slow down your writes. If a service uses several databases, each has its own, like `MAIN_READ_URL` for `main`.

- **Reads can be slightly behind**, usually by less than a second. To read something you just wrote, use `DATABASE_URL`.
- **Never write to it.** The standby refuses writes, but new connections go to the main copy when there's no standby or it's more than 30 seconds behind.
- When the standby takes over or stops following, its connections close and your app has to reconnect.
- A service that was already running gets the address the next time it's updated.

### Why there are never two writers

The main copy holds a five-second lease and renews it every second. If it loses touch with the cluster, it stops accepting anything when the lease runs out. The standby waits two seconds longer before it starts.

Apps that connect in between wait for up to 30 seconds instead of failing.

## On cloud disks

A database can keep its data on a [cloud disk](deploy-file.md#cloud-disks) that outlives its server:

```toml
[databases.main]
engine = "postgres"
version = "18"
copies = 2
disk = "20g"
```

Every copy gets a disk of its own, so this makes two disks of 20 GB.

- **With a standby**, the standby takes over in seconds as usual. If the lost server stays away for two minutes, its disk moves to another server and becomes the new standby.
- **With one copy**, the database starts on another server after two minutes with everything it had saved. It's offline until then.

The disk can only move to a server in the same region or zone, so have one more server there than you have copies.

- Make the disk at least twice as big as your data, and at least 10 GB for Postgres. Rebuilding a standby and upgrading Postgres both need room for a second copy.
- When you add `disk` to a database you already have, it stops while its data is copied over. Don't change `version` in the same deploy.
- To take the disk from your own [disk provider](disk-providers.md), write `disk = { size = "20g", provider = "acme" }`.
- When you go back to fewer copies, the disk that's left over stays until you delete it.

## Limits and tuning

Without `memory` and `cpus`, a database can take the whole server. Set them if it shares one:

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

Postgres allows 100 connections by default, and a service with many copies can use them all up. A pool lets many clients share a few:

```toml
[databases.main]
engine = "postgres"
version = "18"
pool = true
```

Services then also get a `DATABASE_POOL_URL`, or one for each database, like `MAIN_POOL_URL`.

- Each login gets up to 20 connections to each database. Use `pool = { size = 40 }` for more.
- A connection is only yours for one transaction. Use `DATABASE_URL` for migrations, `LISTEN`, advisory locks and `SET`.
- Turning the pool on or off restarts the database.

## Vectors

Postgres databases have [pgvector](https://github.com/pgvector/pgvector) for storing and searching embeddings. Turn it on from your app or a migration:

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

Change `version` to a newer major version and deploy. innaticalOS makes a backup and copies the data into the new version.

- **The database is offline while its data is copied**, so pick a quiet moment.
- **You can't go back** once the new version has started.
- The server needs free space for a second copy of the data. The old one is deleted a day later.
- If the upgrade fails, the old version starts again with everything it had.
- You can still restore older backups. The database is then upgraded again.

If your app uses extensions or depends on a certain version, try it on a copy first.

## Looking inside

Open a database in Deploy to see its size, its connections and how far behind the standby is.

![A database in Deploy, with its size, its connections and a standby that's 0.1 seconds behind](../images/server-database.webp)

You can run queries there too. They're read-only until you turn on **Allow changes**, and they run on the standby when there is one. From your computer:

```sh
inn os db query main "select count(*) from users"
```

## Giving out less access

A service like a reporting tool can have a login that only reads, and can't see everything:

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
| `hide` | Tables it can't read. Write one in another schema like `"billing.invoices"` |
| `hide_columns` | Columns it can't read in tables it otherwise can |
| `connections` | How many connections it can have open at once |
| `statement_timeout` | Stops any query that runs longer |

Hiding needs Postgres and `access = "read"`.

- **Hide views too.** A view that reads a hidden table still shows what's in it.
- A hidden table stays hidden, even if a migration drops it and creates it again.
- New tables become readable within ten minutes.

For people and tools outside the cluster, put the same options in the database's own `logins`. [Tailscale](tailscale.md#databases) shows how to connect.

## Encryption

Connections to Postgres are encrypted, and most drivers need no changes. The certificate authority is at `/etc/innos/ca.crt`. If an old client can't manage it, set `tls = false` on the database.

Redis and MySQL need `tls = true`, and often some setup in the driver:

- **Redis:** `REDIS_URL` starts with `rediss://` and uses port 6380. Point your driver at the certificate authority in `REDIS_CA`.
- **MySQL:** `DATABASE_URL` ends with `ssl-mode` and `ssl-ca`. If your driver expects something else, build the connection from `MYSQL_SSL_CA` and the other `MYSQL_` settings.

## Moving in from somewhere else

You can bring over a Postgres database from another server [with almost no downtime](moving-postgres.md).
