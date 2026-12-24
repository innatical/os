# The deploy file

The deploy file is written in [TOML](https://toml.io). Each service has a section with its name, and the name uses lowercase letters, numbers and hyphens.

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
port = 3000
env = { LOG_LEVEL = "info" }
```

`inn os deploy plan deploy.toml` checks a file and tells you what's wrong with it before anything changes.

## What to run

| Setting | What it does |
| --- | --- |
| `image` | The image to run |
| `build` | A folder in the repository to build instead, like `"."` or `{ context = "api", dockerfile = "Dockerfile.prod" }` |
| `from` | A service from the store, like `"store:immich"` |
| `version`, `settings` | The version and settings of a store service |
| `command`, `entrypoint` | What to start, as a line of text or a list of arguments |
| `workdir`, `user` | The folder it starts in and who it runs as |
| `background` | Set it to `true` for services without a page, so they stay off the home screen |
| `group` | Keeps related services together in the sidebar |

Every service needs exactly one of `image`, `build` or `from`.

### Private images

Name a secret as the password:

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
secrets = ["GHCR_TOKEN"]
registry = { username = "acme-bot", password = "${GHCR_TOKEN}" }
```

## Settings and secrets

`env` sets environment variables. `secrets` lists names the service gets from [its vaults](secrets.md), also as environment variables. You can use a secret inside `env`:

```toml
secrets = ["SMTP_PASSWORD"]
env = { SMTP_URL = "smtp://acme:${SMTP_PASSWORD}@mail.example.com" }
```

`files` puts a file from your repository into the container, like `files = { "/etc/api.toml" = "deploy/api.toml" }`.

## Reaching it

| Setting | What it does |
| --- | --- |
| `port` | The port its page or API answers on |
| `ports` | Any others |
| `domains` | [Addresses on the internet](domains.md) |
| `tunnel` | Publishes those domains through Cloudflare |
| `databases` | The [databases](databases.md) it can use |
| `reached_by` | The only services that may connect to it |

Services reach each other by name, so another service finds this one at `api.innos:3000`, whichever server it's on. Without `reached_by`, all of your services can connect to it. Databases are stricter, and only accept the services that list them.

## Keeping data

A container's own files disappear when it's replaced. Give it a volume for anything that should stay:

```toml
volumes = { data = "/var/lib/acme" }
```

`tmpfs` lists folders to keep in memory, and `read_only = true` makes everything except volumes and `tmpfs` read-only.

A volume lives on one server. If that server is lost, the service is restored on another one from its latest backup, and anything saved since then is gone. [Backups](backups.md) run once a day by default, so that can be a whole day of changes. Back it up more often if that's too much:

```toml
backups = { every = "1h" }
```

The service pauses for a moment each time.

A service with volumes can't be updated without a short stop, and it's slower to come back when a server goes offline. If a service can keep its data in a database instead, it's worth doing.

## Where it runs

| Setting | What it does |
| --- | --- |
| `on` | A server's name, a list of them, `"primary"`, or `"any"`, which is the default |
| `copies` | How many to run, from 1 to 5, each on a server of its own |
| `heal_after` | How long to wait before replacing it when its server is offline, like `"5m"` or `"never"` |
| `memory`, `cpus` | The most each copy can use, like `"512m"` and `0.5` |
| `shm` | The size of its shared memory, like `"1g"` |

`copies` can also be a range that [grows and shrinks](autoscaling.md) with how busy the service is.

## Health checks

A check tells the cluster whether a copy is working, not just running. Deploys and traffic both wait for it, and a copy that keeps failing for a minute is restarted.

```toml
health = { http = "/healthz", start = "30s" }
```

With `http`, the request comes from outside the container, so it works for images that don't have curl or a shell. Any answer from 200 to 399 passes. It goes to `port`, unless you set `health.port`.

You can run a command inside the container instead, with `health = "bin/check"`.

| Setting | Default | |
| --- | --- | --- |
| `interval` | `10s` | How often to check |
| `timeout` | `5s` | How long to wait for an answer |
| `retries` | `3` | How many failures in a row count |
| `start` | | How long after starting that failures are ignored |

Set `start` for anything that takes a while to warm up.

## Stopping and updating

`stop_timeout` is how long a service gets to finish what it's doing before it's killed, and `stop_signal` is the signal it's sent.

New copies normally start before the old ones stop, so for a moment both are running. If that would cause trouble, set `surge = false` and the old copy stops first.

## Numbered copies

Some services need to know which copy they are, like a bot that splits its work into shards. Set `numbered = true`, and each copy gets `INNOS_COPY`, counting from 0, and `INNOS_COPIES`, the total:

```toml
[services.gateway]
background = true
image = "ghcr.io/acme/gateway:2.1"
copies = 4
numbered = true
env = { SHARD_ID = "${INNOS_COPY}", SHARD_COUNT = "${INNOS_COPIES}" }
```

No number ever runs twice at once, and a copy keeps its number when servers come and go. Without any ports, a numbered service can have up to 20 copies, and several can share a server.

## What services are allowed to do

Your services can't gain privileges after they start, and they run without the `NET_RAW`, `MKNOD` and `AUDIT_WRITE` capabilities. To take away the rest as well, list only the ones it needs, or none at all:

```toml
capabilities = ["NET_BIND_SERVICE"]
```

Most programs are fine with `capabilities = []`. If one won't start that way, its log usually says what it was refused.

## Logs

The cluster keeps seven days of logs from every service, with copies on other servers, so you can still read them when a server is down or a container has been replaced. Each server gives them at most 4 GB, and the oldest go first.

Open a service in Deploy and look under Logs, or follow along from your computer:

```sh
inn os logs api -f
inn os logs api --since 1h
```
