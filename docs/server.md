# Running innaticalOS on a server

## Install

```sh
curl -fsSL https://innatical.cloud/install | sudo sh
sudo inn os setup-code
```

To install your own build, run `sudo sh install.sh target/release/innos`. The installer adds Docker if it's missing on most common distributions.

Open `http://<your server>:8090` and enter the code. Then either:

- Link innaticalCloud to get your own address and sign in with your innaticalID.
- Run it on your own, over HTTPS with a self-signed certificate. Check it against `sudo inn os fingerprint`.

`sudo inn os use-local` and `use-cloud` switch between the two.

### Over ssh

```sh
curl -fsSL https://innatical.cloud/install | sh -s -- --client   # not needed on a Mac
inn os install user@server
```

This installs innos and opens setup through an ssh tunnel, so you don't need to open any ports. If the server can't download releases, `--archive <file>` uploads one, and `inn os connect user@server` reopens the tunnel later.

## Update

```sh
sudo inn os update            # on the server
inn os update user@server     # over ssh
```

`--beta` includes pre-releases and `--version <version>` picks one. Going back to an older version needs `--force` and may not work, because the database may have changed. If an update doesn't start, the previous version comes back.

## System updates

innaticalOS also keeps the system underneath it up to date, using apt, dnf, zypper or pacman, whichever the server has. It checks every six hours. By default, security fixes install every day and everything else once a week on Tuesday, in the three hours from 4am UTC. You can pick other days and another time in Settings. The server restarts afterwards if an update needs it.

New versions wait before they install, so a broken or tampered release is usually pulled before it reaches your servers. The wait is two days on most systems. Arch Linux and openSUSE Tumbleweed wait a week, because they take new releases quickly and have to update everything together. Update now skips the wait and installs straight away. If you turn automatic updates off, servers still check and show what's waiting in Settings.

innatical also publishes a signed list of package versions known to be unsafe, such as a release with a backdoor in it. Servers fetch it every hour. Listed versions never install, and on Arch Linux and Tumbleweed nothing installs until the distribution replaces them. If a server already has a listed version, Settings warns you, and the fix installs as soon as the distribution ships one, without waiting for your chosen days. A fix that touches the kernel, system libraries or Docker still moves apps off each server first.

In a cluster, servers update one at a time. Before a server updates, its services move to the other servers and its databases hand their writes to a standby, so services with more than one copy keep running. The cluster waits until every server is online and nothing else is moving, and it pauses if a server fails to update or doesn't come back. A single server is away for a few minutes while it restarts.

You can limit the weekly updates to security fixes too. Systems with read-only roots, like Fedora CoreOS or openSUSE MicroOS, update themselves and are left alone.

## Configure

Settings are optional and go in `/etc/innos/config.json`:

```json
{
  "listen": "0.0.0.0:8090",
  "data_dir": "/var/lib/innos",
  "docker_socket": "/var/run/docker.sock",
  "api_url": "https://api.innatical.com",
  "listen_local": "0.0.0.0:443",
  "lan_ip": null,
  "files_root": "/"
}
```

`"listen": null` stops listening on the network.

## Files

The Files app shows the server from `files_root`. Admins confirm before opening anything outside their home and drives. Deleted items stay in the trash for 30 days.

To open files from your computer, make a password in the Files app and connect over WebDAV to `https://<your address>/files`:

- On a Mac, choose Go > Connect to Server in Finder.
- On Windows, choose Map network drive in File Explorer.
- On Linux, open `davs://<your address>/files` in your file manager.

The password can change any file on the server, so guard it like the admin account. Over Cloud, transfers are slower and large videos don't open, so use `local.<your address>` at home.

## Tailscale

You can reach your servers from your tailnet, whether or not they're linked to innaticalCloud. In Settings, open Tailscale and sign in with Tailscale, or paste an auth key. The server runs Tailscale in its own container, so you don't install anything on the host, and the traffic never goes through Cloud.

The control panel opens at the server's MagicDNS name, such as `docky.your-tailnet.ts.net`, once HTTPS certificates are on in your tailnet's DNS settings. You sign in there the same way as at home: with your server account, or through Cloud on a linked server.

Any service can join your tailnet as its own device. Under Services on the same page, choose Add to tailnet next to a service, then approve it in the Tailscale window that opens. It shows up in your tailnet as `<cluster>-<service>`, such as `homelab-wiki.your-tailnet.ts.net`, using the name you gave the cluster when you set it up. A standalone server uses its own host name instead. Services open at these names without a sign-in, because only devices on your tailnet can reach them. Web services need HTTPS certificates turned on in your tailnet's DNS settings, the same as the control panel.

Each service counts as a device on your Tailscale plan. Tailscale signs devices out after 180 days unless you turn off key expiry for them in the admin console, and when that happens the service shows the approval link again.

In a cluster, the Tailscale settings and the list of services are shared. The leader runs the service devices, and their Tailscale state is kept in the cluster's server vault, so another server takes them over without asking you to approve them again. The server's own Tailscale connection is separate: each server that signs in with a link needs its own sign-in, and its Tailscale settings show the link.

Postgres and MySQL databases can join the same way, so you can reach them from your own computer or a reporting tool. Give the database logins of its own, which take the same options as a service's `databases` entry:

```toml
[databases.main]
engine = "postgres"
logins = { analyst = { name = "shop", access = "read", hide = ["sessions"], statement_timeout = "1m" } }
```

After you add it, the database answers on its usual port, such as `homelab-main.your-tailnet.ts.net:5432`. Connections always reach the database's current writer, so they follow it when a standby takes over, and they're cut off with everything else when a server is fenced. `GET /api/deploy/databases/{name}/logins/{login}` gives an admin the login's password, its address and a ready-made URL. Postgres connections use TLS, and you can check the certificate with the certificate authority the endpoint also returns, using `sslmode=verify-ca`.

The control panel's tailnet name needs port 443 on the server's tailnet address, so it can't share a server whose entry already uses port 443 for public sites. Service devices have addresses of their own and aren't affected.

## Backups

innaticalOS backs up every service, including databases, once a day in the three hours from 3am UTC. In Settings you can back up as often as every hour, pick the days and hours backups may run, and choose how many to keep. By default it keeps one backup for each of the last 24 hours, 7 days, 4 weeks and 3 months. Each backup only stores what changed since the last one. In a cluster, copies also go to other servers.

Postgres and MySQL databases can go back to any second in the last 7 days, not just to a backup. Redis databases restore to a backup only. Before any restore, innaticalOS backs up the service as it is, so you can undo it.

### Sending backups to a bucket

You can also keep backups in an S3-compatible bucket, such as Amazon S3, Cloudflare R2, DigitalOcean Spaces or Backblaze B2. In Settings, open Backups, choose your provider and enter the bucket and its access keys. Backups go to the bucket after they're made, and databases send their changes every minute, so a database can still go back to any point in the last 14 days even if its server is lost. The bucket keeps more history by default: 30 days, 12 weeks and 12 months.

Everything is encrypted on the server before it's sent, so the storage provider can't read it. The key lives in the server vault. When you connect a bucket, innaticalOS shows a recovery key once. Keep it somewhere safe, outside the server. You can show it again in Settings while the vault is unlocked.

### Restoring on a new server

If you lose a server or a whole cluster, install innaticalOS on a new one and open Settings, then Backups. Connect the same bucket with its access keys and the recovery key. The bucket's services are listed, and you can restore each one, restore a database to a point in time, or restore everything that's missing in one go.

## Monitoring

### Prometheus

Each server serves metrics in the Prometheus text format at `/metrics`, on the same address you open the control panel at. They cover each service's containers, each database's role and replication, backups, offsite copies, alerts, the cluster's leader and quorum, and the host's processor, memory and disks. `/metrics/cluster` asks every server in the cluster at once, labels each one by server, and adds how many bytes each database standby is behind its writer.

Scrapes need the cluster's scrape token, which an admin can read from `GET /api/metrics/token` and replace with `POST /api/metrics/token`. Send it as a bearer token:

```yaml
scrape_configs:
  - job_name: innos
    scheme: https
    authorization:
      credentials: innm_...
    static_configs:
      - targets: ["docky.your-tailnet.ts.net"]
```

A server that isn't linked to Cloud uses a self-signed certificate at home, so either trust it in `tls_config` or scrape it over Tailscale.

### Alert webhooks

When you set an alert webhook, innaticalOS makes a signing secret and shows it once. Every request it sends carries an `X-Innos-Timestamp` header with the time in Unix seconds and an `X-Innos-Signature` header of the form `sha256=<hex>`. To check a request, compute the HMAC-SHA256 of the timestamp, a dot and the raw request body, using the whole secret as the key, and compare its hex digest with the header in constant time. Reject requests whose timestamp is more than five minutes old so a captured request can't be replayed. You can rotate the secret in Settings, under Alerts, and the old one stops working right away.

```python
expected = "sha256=" + hmac.new(secret.encode(), f"{timestamp}.".encode() + body, hashlib.sha256).hexdigest()
ok = hmac.compare_digest(expected, signature) and abs(time.time() - int(timestamp)) < 300
```

## Running services in a cluster

Your own services run with no extra privileges. innaticalOS turns on `no-new-privileges`, drops the `NET_RAW`, `MKNOD` and `AUDIT_WRITE` capabilities, and keeps each copy's logs to 100 MB. To drop every capability and add back only the ones a service needs, list them:

```toml
[services.api]
background = true
image = "ghcr.io/acme/api:1.4"
secrets = ["GHCR_TOKEN"]
registry = { username = "acme-bot", password = "${GHCR_TOKEN}" }
capabilities = ["NET_BIND_SERVICE"]
reached_by = ["web"]
```

`registry` signs in to a private registry before pulling, using one of the service's secrets as the password. `reached_by` limits which services can connect to this one. Without it, every service can, except for databases, which only the services that list them in `databases` can reach. Each service sits on its own network, so it can't reach another service's containers directly either. A service picks up these rules the next time it's deployed.

When a service without volumes is updated, each server starts the new copy next to the old one and stops the old one once the new one is healthy, so the update causes no downtime. If the new copy never becomes healthy, the old one keeps running. Set `surge = false` on a service that must never run twice at once, and it stops before it starts again instead. Services with volumes and numbered copies always do that.

A copy that fails its health check for a minute is restarted. Traffic and updates also wait for a new copy to pass its check before they move to it. A check can be a command that runs inside the container, or a path that innaticalOS requests over HTTP from outside it, so images without curl or a shell can still be checked:

```toml
[services.api]
background = true
image = "ghcr.io/acme/api:1.4"
port = 3000
health = { http = "/healthz", start = "30s" }
```

A response from 200 to 399 passes. The request goes to the service's `port`, or to `health.port` if it's one of the service's other ports. Checks run every 10 seconds and time out after 5 by default, and you can change that with `interval` and `timeout`. A copy counts as failing after `retries` failures in a row, which is 3 by default, and failures in the first `start` after it starts don't count.

When a server goes offline, a service without volumes gets a fresh copy on another server after a minute, and a service with volumes is restored from its latest backup after `heal_after`, which is ten minutes by default.

Some services need to know which copy they are, like a bot that splits its work into shards. Set `numbered = true`, and each copy gets `INNOS_COPY`, a number from 0, and `INNOS_COPIES`, the total. You can also use them inside `env`:

```toml
[services.gateway]
background = true
image = "ghcr.io/acme/gateway:2.1"
copies = 4
numbered = true
env = { SHARD_ID = "${INNOS_COPY}", SHARD_COUNT = "${INNOS_COPIES}" }
```

Every number runs exactly once. A copy keeps its number when other servers come and go, so only the copies that were on a lost server move. A numbered service without ports can run up to 20 copies and stacks several on one server when there are more copies than servers. A service with ports still runs one copy per server.

### Databases

Postgres can wait for its standby before a write counts, so a takeover never loses a saved change. Set `synchronous = true` on a database with two copies. If the standby falls behind or goes offline, writes stop waiting so the database stays available, and they wait again once it catches up.

```toml
[databases.main]
engine = "postgres"
version = "18"
copies = 2
synchronous = true
settings = { shared_buffers = "1GB", work_mem = "16MB" }
```

Connections to Postgres use TLS, and the server's certificate is checked. Each service that lists a Postgres database gets a `DATABASE_URL` with `sslmode=verify-full` and the cluster's certificate authority at `/etc/innos/ca.crt`, plus `PGSSLMODE` and `PGSSLROOTCERT` for clients that read those instead, so most drivers connect securely without any changes. The cluster makes its certificate authority and each database's certificate on its own. Set `tls = false` on a database if one of its clients can't use TLS.

A service that only needs to read, like a reporting tool, can have a read-only login that doesn't see everything:

```toml
[services.reports]
background = true
image = "ghcr.io/acme/reports:3"
databases = { main = { name = "shop", access = "read", hide = ["sessions"], hide_columns = { users = ["password_hash"] }, connections = 5, statement_timeout = "30s" } }
```

`hide` lists tables the login can't read, and `hide_columns` lists columns it can't read in tables it otherwise can. Name a table in another schema like `"billing.invoices"`. Hiding needs Postgres and `access = "read"`. A hidden table stays hidden even if a migration drops and creates it again, and tables and columns added later become readable within ten minutes. A view can still show what's in a hidden table, so hide views like that too.

`connections` limits how many connections the login can open at once, and `statement_timeout` stops any query that runs longer. `connections` works with MySQL too. Read-only logins also can't start a write, even by accident.

`settings` changes Postgres settings such as `shared_buffers`, `work_mem`, `max_connections`, `statement_timeout` and `shared_preload_libraries`. innaticalOS refuses a different major `version` or engine for an existing database, because the new version can't open the old files. Pin `version` so a newer default never applies to it, and move to a new major version with a dump and restore.

A server that loses touch with the rest of the cluster makes its databases read-only after eight seconds and stops passing connections to them. If that doesn't work, it pauses the database until the cluster is back. A standby only takes over after 25 seconds, so the old writer has always stopped first. Clusters need at least three servers for this, because with two neither side can tell which one is cut off.

### Moving a database in from another Postgres

You can move a database from a Postgres server outside the cluster with almost no downtime. innaticalOS copies the schema and the data, then keeps the copy up to date with logical replication while your apps still write to the old server. When you're ready, a cutover stops writes on the old server, waits for the last change to arrive, and switches over in a few seconds.

The old server needs Postgres 10 or newer, no newer than the database you're moving into, with `wal_level = logical`. innaticalOS connects as a superuser, so it needs a superuser login and a network path to the old server, such as over your tailnet. Extensions the old database uses must also be available in the new one.

Start by giving the database a name inside your Postgres service. That name has to be new or empty:

```sh
curl -X POST https://<server>/api/services/main/database/imports \
  -d '{"database": "shop", "from": "postgres://postgres:<password>@100.64.0.5:5432/shop?sslmode=require"}'
```

Logical replication can't follow updates or deletes on a table without a primary key, and the old server would start refusing them once replication starts. innaticalOS checks for these tables first and stops with a list of them. Add primary keys, or send `"full_identity": true` to have those tables log whole rows instead.

`GET /api/services/main/database/imports` shows how many tables have finished copying and how far the copy is behind the old server, in bytes. Don't change the schema on the old server until the move is over, because schema changes aren't replicated.

Once every table has copied and the copy is close to caught up, cut over:

```sh
curl -X POST https://<server>/api/services/main/database/imports/shop/cutover
```

The cutover makes the old database read-only, ends its open connections and waits until every change has arrived. It then compares the row count of every table on both sides, carries over the sequences, refreshes materialized views and stops replicating. If any count differs, it stops before switching, leaves the old server read-only and tells you which tables differ, and you can run the cutover again. Point your apps at the new database afterwards. The old database stays read-only so nothing writes to it by mistake.

To stop a move, `DELETE /api/services/main/database/imports/shop`. That removes the replication from both servers and makes the old database writable again, and the copied tables stay in place until you drop them.

### Scheduled jobs

A job runs a container on a schedule and stops when its command ends. Jobs take `image` or `build`, `command`, `env`, `secrets` and `databases` just like services, and they get the same locked-down settings and database connections.

```toml
[jobs.cleanup]
image = "ghcr.io/acme/tools:2"
command = ["cleanup", "--older-than", "30d"]
schedule = "0 3 * * *"
timezone = "Europe/London"
timeout = "30m"
secrets = ["API_TOKEN"]
databases = { main = "api" }

[jobs.report]
from = "api"
command = "bin/report"
schedule = "@hourly"
```

`schedule` uses the five cron fields, or a shortcut like `@daily`, and follows UTC unless you set `timezone`. `from` runs a job with one of your services' images, environment, secrets and databases, so you only need to give it a command. A job that runs past its `timeout`, which is an hour by default, is stopped. `on` limits which servers a job runs on, in the same way as for services.

Each time a job is due, it runs once on a single server. A new run is skipped while the last one is still going, unless you set `overlap = "allow"`. If the cluster was down when a job was due, it runs once when the cluster is back, however many times it was missed.

The last 20 runs of each job are kept with their exit code and the end of their log, and a failed run raises an alert. `GET /api/deploy/jobs` lists jobs with their runs, and `POST /api/deploy/jobs/{name}/run` runs one now.

### Migrations

A job with `before` runs ahead of the services it lists, such as a database migration that several services rely on:

```toml
[jobs.migrate]
from = "api"
command = ["bin/migrate"]
before = ["api", "worker"]
```

When a deploy would install or update any of those services, the job runs once on a single server first. Their new copies start only after it succeeds, and the copies already running keep serving in the meantime, so a migration has to work with the version that's still running. Moving a copy or replacing a lost server doesn't wait for it.

The job runs again whenever its own settings or any of the listed services change. If it fails, the deploy shows the error and the services stay on the version they had. It tries again after a minute, and then waits twice as long each time, up to 30 minutes. Running it yourself with `POST /api/deploy/jobs/{name}/run` also counts, so a fixed database lets the deploy carry on straight away. A migration can still have a `schedule`, but it doesn't need one.

## Autoscaling

A cluster can change how many copies of your own services run, and with a cloud account it can add and remove servers too. Both are set in the deploy file.

### Copies

Give `copies` a range instead of a number, and the cluster adds copies when they're busy and removes them when they're quiet:

```toml
[services.web]
background = true
image = "ghcr.io/me/web:1.4"
cpus = 1
copies = { min = 2, max = 10, cpu = "70%" }
```

`cpu` is how busy each copy should be on average, measured against its `cpus` limit or one core if it has none. `memory` works the same way against its `memory` limit. With neither, the target is 70% CPU. The cluster adds copies after a minute over the target and removes them after five minutes under it. Store services and databases keep a fixed number of copies.

Without a `[servers]` section, copies only grow to the number of servers that can run them.

### Servers

A `[servers]` section lets the cluster make servers in your cloud account when copies don't fit, and delete them once they've been idle:

```toml
[servers]
min = 0
max = 5
idle_after = "10m"

[servers.digitalocean]
region = "nyc3"
size = "s-2vcpu-4gb"
vpc = "5a4981aa-9653-4bd1-bef5-d6bff52042e4"
```

`min` and `max` count only servers the cluster made, so servers you added yourself are never counted or removed. The cluster keeps at least `min` of its own servers running even when they're idle, and makes up to `max` when copies don't fit.

New servers run Debian 12, install innaticalOS when they first start, and join the cluster on their own. They never vote in the cluster and never become the primary, so they can come and go safely. The cluster moves copies off a server before deleting it, and it never deletes a server it didn't make.

The cluster reads your cloud keys from the server vault:

| Cloud | Section | Secrets |
| --- | --- | --- |
| DigitalOcean | `[servers.digitalocean]` with `region`, `size`, and optionally `vpc`, `tags`, `ssh_keys`, `image` | `DIGITALOCEAN_TOKEN` |
| AWS | `[servers.aws]` with `region`, `size`, and optionally `subnet`, `security_groups`, `key_name`, `disk`, `image` | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` |
| Google Cloud | `[servers.google]` with `zone`, `size`, and optionally `project`, `network`, `subnet`, `tags`, `disk`, `image` | `GOOGLE_CREDENTIALS` (a service account key) |
| Azure | `[servers.azure]` with `subscription`, `resource_group`, `location`, `size`, `subnet`, and optionally `network_security_group`, `ssh_key`, `disk`, `image` | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` |

New servers have to reach the cluster at the addresses its servers advertise, so run the cluster in the same cloud network you give the new servers, and let that network's firewall allow traffic between them. If a server doesn't join within 30 minutes, the cluster deletes it and waits before trying again.
