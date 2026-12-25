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

`env` sets environment variables. `secrets` lists names the service gets from [its vaults](secrets.md), also as environment variables, or [as files](secrets.md#as-a-file). You can use a secret inside `env`:

```toml
secrets = ["SMTP_PASSWORD"]
env = { SMTP_URL = "smtp://acme:${SMTP_PASSWORD}@mail.example.com" }
```

`identity` lets a service use AWS, Google Cloud or Azure [without a saved key](cloud-access.md).

`files` puts a file from your repository into the container, like `files = { "/etc/api.toml" = "deploy/api.toml" }`.

## Reaching it

| Setting | What it does |
| --- | --- |
| `port` | The port its page or API answers on |
| `ports` | Any others, like `9090` or `"8125/udp"` |
| `domains` | [Addresses on the internet](domains.md), like `example.com`, `example.com/api` or `*.example.com` |
| `public` | [Ports on the internet](domains.md#other-ports), like `"25565"` or `"19132/udp"`, for anything that isn't a website |
| `visitors` | [Limits, address lists, sign-in, staying on one copy, headers and redirects](visitors.md) for people who come in from outside |
| `dns` | [Keeps those domains' DNS records](domains.md#letting-innaticalos-look-after-dns) |
| `certificate` | [Your own certificate](domains.md#using-your-own-certificate) for those domains |
| `protocol` | Set it to `"h2c"` for [gRPC](domains.md#http2-and-grpc) |
| `tunnel` | Publishes those domains through Cloudflare |
| `databases` | The [databases](databases.md) it can use |
| `reached_by` | The only services that may connect to it |
| `reaches` | [The only things it may connect to](#limiting-what-it-reaches) |

Services reach each other by name, so another service finds this one at `api.innos:3000`, whichever server it's on. Without `reached_by`, all of your services can connect to it. Databases are stricter, and only accept the services that list them.

A UDP port works the same way, at `statsd.innos:8125`. Packets from the same place go to the same copy until it's been quiet for a minute. UDP never promises that a packet arrives, so the service has to cope if one doesn't.

### Limiting what it reaches

A service can connect to anything on the internet and to all of your services, unless you list what it needs:

```toml
[services.api]
image = "acme/api"
background = true
databases = ["main"]
reaches = ["search", "api.example.com:443", "smtp.example.com:587"]
```

List your own services by name, and anything outside as a domain with its port. Write `"internet"` to allow everything outside, or `reaches = []` to allow nothing. The databases it lists are always allowed, and jobs that run from a service follow the same limits.

Without `"internet"`, a few things work differently:

- It needs `background = true`, because the control panel can't open it. Its domains still work.
- Only TCP connections get out, and only to the exact domains you list. Addresses in numbers and wildcards aren't allowed.
- It can still connect to the server it runs on, so keep a password on anything that listens there.

## Keeping data

A container's own files disappear when it's replaced. Give it a volume for anything that should stay:

```toml
volumes = { data = "/var/lib/acme" }
```

`tmpfs` lists folders to keep in memory, and `read_only = true` makes everything except volumes and `tmpfs` read-only.

A volume like this lives on one server. If that server is lost, the service is restored on another one from its latest backup, and anything saved since then is gone. [Backups](backups.md) run once a day by default, so that can be a whole day of changes. Back it up more often if that's too much:

```toml
backups = { every = "1h" }
```

The service pauses for a moment each time.

### Cloud disks

On DigitalOcean, AWS, Google Cloud and Azure, a volume can be on a disk of its own instead, which outlives the server it's attached to:

```toml
volumes = { data = { path = "/var/lib/acme", disk = "10g" } }
```

If the server is lost, the disk is attached to another one after two minutes, and the service starts there with everything it had saved. Moving the service brings the disk along too, so nothing is copied.

The cluster needs a key for your cloud to make disks, so put it in the server vault. These are the same ones that [adding servers](autoscaling.md#servers) uses:

| Cloud | Secrets | The disk stays in one |
| --- | --- | --- |
| DigitalOcean | `DIGITALOCEAN_TOKEN` | Region |
| AWS | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | Availability zone |
| Google Cloud | `GOOGLE_CREDENTIALS` | Zone |
| Azure | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` | Availability zone, or region if the server has no zone |

Your cloud charges you for the disk. You need a second server in the same region or zone, with room for the service. On AWS, use instances built on Nitro, which is nearly all of the current ones. On Google Cloud, use a machine type that takes balanced persistent disks. On Azure, disks go in the resource group of your servers, so give the app the Virtual Machine Contributor role there. Servers in a uniform scale set can't use them.

- Either all of a service's volumes are on disks, or none are, and the service runs a single copy.
- Sizes are whole gigabytes. You can make a disk bigger later, but not smaller.
- When you give a volume a disk, the service stops while its data is copied over.
- A disk isn't a backup, because it can't undo a mistake. Keep the backups on.

Disks are never deleted with their service. Once you're sure you don't need one, delete it with `inn os disks delete`. `inn os disks` lists them all.

Your servers are somewhere else? You can [write your own disk provider](disk-providers.md).

Databases can't use cloud disks. Give them a [standby](databases.md) instead, which takes over sooner.

### Shared storage

If you already have a file server, like a NAS, Amazon EFS or Google Filestore, every copy of a service can use the same folder on it over NFS:

```toml
copies = 3
volumes = { media = { path = "/media", shared = "nfs://10.0.0.5/media" } }
```

The service still counts as one without volumes. It can run as many copies as you like, on any server, and updates don't need a stop. [Jobs](jobs.md) can use shared storage as well.

| Setting | What it does |
| --- | --- |
| `shared` | The file server's address, with a port if it isn't the usual one, and the folder |
| `read_only` | Set it to `true` if the service only reads |
| `version` | `"3"`, `"4"`, `"4.1"` or `"4.2"`. It's `"4.1"` if you leave it out, and basic Filestore needs `"3"` |

- Your servers connect to the file server, not the container, so it has to let your servers in.
- Files keep the user and group numbers the container writes them with. If a service isn't allowed to write, the folder on the file server belongs to someone else.
- innaticalOS doesn't back this storage up. The file server has to do that.
- When the file server is down, anything that reads from it waits until it's back.
- With version 3, a file that's locked on one server isn't locked on the others.

A [project](projects.md) can only use folders that the cluster file gives it, along with anything inside them:

```toml
[projects.shop]
storage = ["nfs://10.0.0.5/media/shop"]
```

Don't keep a database's files on shared storage. It's slow for that, and most databases don't support it.

### Without volumes

A service with its own volumes can't be updated without a short stop, and it's slower to come back when a server goes offline. If a service can keep its data in a database instead, it's worth doing.

## Where it runs

| Setting | What it does |
| --- | --- |
| `on` | A server's name, a list of them, [labels](#zones-labels-and-processors) to look for, `"primary"`, or `"any"`, which is the default |
| `copies` | How many to run, up to 500, or up to 50 for a service with volumes |
| `heal_after` | How long to wait before replacing it when its server is offline, like `"5m"` or `"never"` |
| `memory`, `cpus` | The most each copy can use, like `"512m"` and `0.5` |
| `needs` | What each copy needs to run, like `{ memory = "256m", cpus = 0.25 }`, for choosing a server |
| `priority` | `"high"` or `"low"`, for [when there isn't enough room](#choosing-a-server) |
| `shm` | The size of its shared memory, like `"1g"` |
| `gpus` | How many [GPUs](#gpus) each copy gets, like `1` |

Copies are spread evenly over your servers, and share them when there are more copies than servers. When a server goes offline, the others take over its copies, and they spread out again once it's back. A service with volumes runs at most one copy on each server.

`copies` can also be a range that [grows and shrinks](autoscaling.md) with how busy the service is.

Set `copies = "every"` to run one on each server, which suits something like a monitoring agent. Servers that join later get a copy too. This includes servers that only take traffic, but not witnesses. Use `on` with a list or with labels to pick the servers.

### Zones, labels and processors

You can [give servers a zone and labels](clusters.md#zones-and-labels) and ask for them with `on`:

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
port = 3000
copies = 3
on = { ssd = true, zone = ["a", "b"], arch = "arm64" }
```

A server has to match every one of them, and a list means that any of its values will do. `zone` is the server's zone and `arch` is its processor, `"amd64"` or `"arm64"`. When you change a server's labels, services that no longer match move to a server that does.

You don't need `on` to spread copies over zones. A new copy goes to the zone that has the fewest of them, as long as there's room, and the standby of a database goes to another zone than the one taking writes.

If your servers have different processors, the cluster asks the registry which ones each image is made for and only runs it on those. When the registry can't say, the image can go anywhere.

### Choosing a server

The cluster adds up what the services on each server need, and only puts a new one where there's room. If it fits on several, it goes where the largest share is left. When it doesn't fit anywhere, it waits, and Deploy says how much it needs and how much is free.

`needs` is what counts here. Without it, `memory` and `cpus` are counted instead. A service with none of these isn't counted, so set at least `needs.memory` on everything if you want servers never to run out. Store services and databases can have `needs` too.

Set `priority = "high"` on what has to run even when the servers are full, or `priority = "low"` on what can wait. When something has no room, services with a lower priority make way for it. They move to another server if they fit there, and wait for room if they don't. Databases, services with volumes and services on every server never make way, and neither do services that don't say what they need.

Part of each server is held back for the system, which is a quarter of the first 2 GB of memory and a twentieth of the rest. Anything that's already running stays where it is, even if its server turns out to be too full. Jobs prefer a server with room, but run anyway if there isn't one.

A server whose disk is [almost full](help.md#the-disk-is-full) is only chosen when no other will do. With less than 2 GB free, nothing new starts on it at all.

If there's no room for the extra copy during an update, and other servers are running the service, the old copy stops first.

### GPUs

Install NVIDIA's driver and its [Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html) on each server that has GPUs, then restart Docker. The cluster counts the GPUs by itself after that:

```toml
[services.model]
image = "acme/model"
port = 8000
gpus = 1
copies = 2
```

Each copy gets whole GPUs that nothing else uses, and it only runs on a server that has enough of them free. Copies are [numbered](#numbered-copies) and there's a fixed number of them. A copy stops before its new version starts, because the new one needs the same GPU.

Jobs can have `gpus` too. A job that runs from a service doesn't get that service's GPUs, so set `gpus` on the job if it needs any. If none are free when it's due, that run fails.

## Health checks

A check tells the cluster whether a copy is working, not just running. Deploys and traffic both wait for it. A copy that was working and starts to fail is restarted after about ten seconds, and one that never worked after a minute. If it keeps failing, the restarts get further apart.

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

### Pausing traffic

Sometimes a copy is fine but shouldn't get visitors for a while, such as when it's loading a cache or has lost its connection to something it needs. Restarting wouldn't help, so give the service a second check for that:

```toml
health = { http = "/healthz" }
ready = { http = "/ready", interval = "2s" }
```

`ready` takes the same settings as `health`. A copy that fails it gets no new connections until it passes again, and is never restarted for it. Connections that are already open stay open. A deploy waits for both checks.

If every copy fails `ready`, nothing answers. Don't let it depend on something all of them share, like a database, unless an error is worse than a slow page.

## Stopping and updating

`stop_timeout` is how long a service gets to finish what it's doing before it's killed, and `stop_signal` is the signal it's sent.

New copies normally start before the old ones stop, so for a moment both are running. When a server runs several, they're replaced a few at a time. If that would cause trouble, set `surge = false` and the old copy stops first.

With `rollout`, a new version is [tried on some visitors first](deploys.md#trying-a-version-on-some-visitors-first).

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

No number ever runs twice at once, and a copy keeps its number when servers come and go.

## Several containers in one service

Some services need a helper next to every copy, like a proxy or something that ships its files elsewhere. Add it under `with`:

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
port = 3000
scratch = { config = "/etc/api" }

[services.api.with.proxy]
image = "ghcr.io/acme/proxy:3"
health = { http = "/up", port = 9000 }

[services.api.with.setup]
image = "ghcr.io/acme/setup:1"
first = true
scratch = { config = "/out" }
```

Each copy of `api` now has its own `proxy`, and they start, stop, move and scale together. They share a network, so they reach each other at `localhost`, and all the ports belong to the service. A copy only gets traffic while everything next to it is healthy too.

A container with `first = true` runs to the end before the copy starts. If there are several, they run one at a time in the order of their names. When one fails, the new version doesn't start and the old one stays. It runs for every new copy, so for something that should happen once per deploy, like migrating a database, use [a job](jobs.md) instead.

- They take the same settings as any container, and get the service's secrets and databases as well.
- `scratch` is a folder that a copy's containers share. It goes away with the copy, so don't keep anything there.
- They can use the service's `volumes` too, if you list the same volume in both.
- Limits like `memory` and `cpus` are for each container. Placement and `needs` count them together.

To run something in one of them, use `inn os exec api --part proxy`.

## What services are allowed to do

A service can't look at the cluster or change it, unless you give it [the API](api.md) with `api`.

Your services can't gain privileges after they start, and they run without the `NET_RAW`, `MKNOD` and `AUDIT_WRITE` capabilities. To take away the rest as well, list only the ones it needs, or none at all:

```toml
capabilities = ["NET_BIND_SERVICE"]
```

Most programs are fine with `capabilities = []`. If one won't start that way, its log usually says what it was refused.

## Logs

The cluster keeps seven days of logs from every service, with copies on other servers, so you can still read them when a server is down or a container has been replaced. Each server gives them at most 4 GB, and the oldest go first. You can change both in the cluster's file:

```toml
[logs]
keep = "30d"
space = "20g"
```

`keep` can be up to 90 days. `space` includes the copies a server holds for others.

Open a service in Deploy and look under Logs, or follow along from your computer:

```sh
inn os logs api -f
inn os logs api --since 1h
```

### Sending them somewhere else

The cluster can also send every new line to a log service that takes OpenTelemetry over HTTP, which most of them do:

```toml
[logs.send]
url = "https://logs.example.com/v1/logs"
headers = { Authorization = "Bearer ${LOGS_TOKEN}" }
```

Use the full address, including the path, and put the token in the server vault. Each line arrives with the names of its service, project, container and server.

If the log service is down, each server continues from where it stopped once it's back, as long as the lines are still kept. You get an [alert](alerts.md) after ten minutes of trouble.
