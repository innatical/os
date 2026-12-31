# The deploy file

The deploy file is written in [TOML](https://toml.io). Each service has a section with its name, in lowercase letters, numbers and hyphens:

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
port = 3000
env = { LOG_LEVEL = "info" }
```

To check a file before anything changes, run `inn os deploy plan deploy.toml`.

## What to run

Every service needs exactly one of `image`, `build` or `from`.

| Setting | What it does |
| --- | --- |
| `image` | The image to run |
| `build` | A folder in the repository to build instead, like `"."` or `{ context = "api", dockerfile = "Dockerfile.prod" }` |
| `from` | A service from the store, like `"store:immich"` |
| `version`, `settings` | The version and settings of a store service |
| `command`, `entrypoint` | What to start, as a line of text or a list of arguments |
| `workdir`, `user` | The folder it starts in and who it runs as |
| `background` | Set it to `true` for services without a page to open |
| `group` | Keeps related services together in the sidebar |

Your own services stay off the home screen. Open one with **Open** on its page in Deploy. Services from the store are on the home screen as usual.

### Private images

Name a secret as the password:

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
secrets = ["GHCR_TOKEN"]
registry = { username = "acme-bot", password = "${GHCR_TOKEN}" }
```

## Settings and secrets

| Setting | What it does |
| --- | --- |
| `env` | Sets environment variables |
| `secrets` | Names the service gets from [its vaults](secrets.md#secrets-for-services), as environment variables or [as files](secrets.md#as-a-file) |
| `files` | Puts a file from your repository into the container, like `{ "/etc/api.toml" = "deploy/api.toml" }` |
| `identity` | Lets it use AWS, Google Cloud or Azure [without a saved key](cloud-access.md) |

You can use a secret inside `env`:

```toml
secrets = ["SMTP_PASSWORD"]
env = { SMTP_URL = "smtp://acme:${SMTP_PASSWORD}@mail.example.com" }
```

## Reaching it

Services reach each other by name, so another service finds this one at `api.innos:3000`, whichever server it's on.

| Setting | What it does |
| --- | --- |
| `port` | The port its page or API answers on |
| `ports` | Any others, like `9090` or `"8125/udp"` |
| `domains` | [Addresses on the internet](domains.md), like `example.com`, `example.com/api` or `*.example.com` |
| `public` | [Ports on the internet](domains.md#other-ports), like `"25565"` or `"19132/udp"`, for anything that isn't a website |
| `visitors` | [Limits, address lists, sign-in, staying on one copy, headers and redirects](visitors.md) for people who come in from outside |
| `dns` | [Keeps those domains' DNS records](domains.md#letting-innaticalos-look-after-dns) |
| `certificate` | [Your own certificate](domains.md#using-your-own-certificate) for those domains |
| `protocol` | Set it to `"h2c"` for [gRPC](domains.md#http2-and-grpc), or to `"tls"` if the service [does its own encryption](domains.md#services-with-their-own-encryption) |
| `tunnel` | [Publishes those domains through Cloudflare](domains.md#without-opening-ports) |
| `databases` | The [databases](databases.md) it can use |
| `reached_by` | The only services that may connect to it |
| `reaches` | [The only things it may connect to](#limiting-what-it-reaches) |

Without `reached_by`, all of your services can connect to it. Databases only accept the services that list them.

With UDP, packets from the same place go to the same copy until it's been quiet for a minute.

### Limiting what it reaches

A service can connect to anything, unless you list what it needs:

```toml
[services.api]
image = "acme/api"
background = true
databases = ["main"]
reaches = ["search", "api.example.com:443", "smtp.example.com:587"]
```

- List your own services by name, and anything outside as a domain with its port.
- `"internet"` allows everything outside, and `reaches = []` allows nothing.
- The databases it lists are always allowed.
- Jobs that run from the service follow the same limits.

Without `"internet"`, a few more rules apply:

- It needs `background = true`, because the control panel can't open it. Its domains still work.
- Only TCP gets out, and only to the exact domains you list. IP addresses and wildcards aren't allowed.
- It can still connect to the server it runs on, so keep a password on anything that listens there.

## Keeping data

A container's own files disappear when it's replaced. Use a volume for anything that should stay:

```toml
volumes = { data = "/var/lib/acme" }
```

There are three places to keep it:

| | If the server is lost | Copies |
| --- | --- | --- |
| A volume on one server | You go back to the latest backup | One on each server |
| A [cloud disk](#cloud-disks) | Everything moves to another server | One |
| [Shared storage](#shared-storage) | Nothing happens to it | As many as you like |

**With an ordinary volume, you can lose up to a day of changes**, because [backups](backups.md) run once a day. Back it up more often if that's too much. The service pauses for a moment each time.

```toml
backups = { every = "1h" }
```

`tmpfs` lists folders to keep in memory. `read_only = true` makes everything except volumes and `tmpfs` read-only.

### Cloud disks

On DigitalOcean, AWS, Google Cloud and Azure, a volume can have a disk of its own that outlives the server:

```toml
volumes = { data = { path = "/var/lib/acme", disk = "10g" } }
```

If the server is lost, the disk is attached to another one after two minutes, with everything on it.

You need a second server in the same region or zone with room for the service, and a key for your cloud in the server vault. It's the same key that [adding servers](autoscaling.md#servers) uses:

| Cloud | Secrets | The disk stays in one |
| --- | --- | --- |
| DigitalOcean | `DIGITALOCEAN_TOKEN` | Region |
| AWS | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | Availability zone |
| Google Cloud | `GOOGLE_CREDENTIALS` | Zone |
| Azure | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` | Availability zone, or region if the server has no zone |

Some clouds need a little more:

- **AWS** needs instances built on Nitro, which is nearly all of the current ones.
- **Google Cloud** needs a machine type that takes balanced persistent disks.
- **Azure** puts disks in your servers' resource group, so give the app the Virtual Machine Contributor role there. Servers in a uniform scale set can't use them.

A few rules apply everywhere:

- Put all of a service's volumes on disks, or none. The service runs a single copy.
- Sizes are whole gigabytes. You can make a disk bigger later, but not smaller.
- When you give an existing volume a disk, the service stops while its data is copied.
- Keep the backups on, because a disk can't undo a mistake.

Your cloud charges for each disk, and **disks aren't deleted with their service**. List them with `inn os disks`, and delete one with `inn os disks delete`.

Databases can use cloud disks too, and [each copy gets its own](databases.md#on-cloud-disks). For another cloud, you can [write a disk provider](disk-providers.md).

### Shared storage

Every copy of a service can use the same folder on a file server you already have, like a NAS, Amazon EFS or Google Filestore:

```toml
copies = 3
volumes = { media = { path = "/media", shared = "nfs://10.0.0.5/media" } }
```

The service can run anywhere and updates without a stop. [Jobs](jobs.md) can use shared storage too.

| Setting | What it does |
| --- | --- |
| `shared` | The file server's address, with a port if it isn't the usual one, and the folder |
| `read_only` | Set it to `true` if the service only reads |
| `version` | `"3"`, `"4"`, `"4.1"` or `"4.2"`. It's `"4.1"` if you leave it out, and basic Filestore needs `"3"` |

- **innaticalOS doesn't back this storage up**, so the file server has to.
- **Don't keep a database's files on it.** It's slow, and most databases don't support it.
- Your servers connect to the file server, not the container, so it has to let them in.
- If a service isn't allowed to write, the folder belongs to another user. Files keep the user and group numbers the container uses.
- When the file server is down, anything that reads from it waits.
- With version 3, a file that's locked on one server isn't locked on the others.

A [project](projects.md) can only use folders that the cluster's file gives it, and what's inside them:

```toml
[projects.shop]
storage = ["nfs://10.0.0.5/media/shop"]
```

### Without volumes

Keep data in a database instead of a volume when you can. The service then updates without a stop and comes back sooner when a server goes offline.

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

Copies are spread evenly over your servers, and spread out again when a server comes back. A service with volumes runs at most one copy on each server.

`copies` has two other forms:

- A range [grows and shrinks](autoscaling.md) with how busy the service is.
- `copies = "every"` runs one on each server, including ones that join later but not witnesses. That suits a monitoring agent. Use `on` to pick the servers.

### Zones, labels and processors

You can [give servers a zone and labels](clusters.md#zones-and-labels) and ask for them with `on`:

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
port = 3000
copies = 3
on = { ssd = true, zone = ["a", "b"], arch = "arm64" }
```

A server has to match all of them, and any value in a list will do. `arch` is `"amd64"` or `"arm64"`. If you change a server's labels, services that no longer match move away.

Some of this happens without `on`:

- Copies spread over zones as long as there's room, and a database's standby goes to another zone than the main copy.
- An image only runs on processors it's made for, if the registry says which those are.

### Choosing a server

A new copy goes to the server with the largest share of free room. If it doesn't fit anywhere, it waits, and Deploy says how much it needs.

**Set at least `needs.memory` on everything**, so servers never run out. Without `needs`, the cluster counts `memory` and `cpus`. A service with none of these isn't counted at all.

When servers are full, `priority` decides:

- Services with a lower priority make way for ones with a higher priority. They move to another server or wait.
- Databases, services with volumes, services on every server and services that don't say what they need never make way.

A few more things affect the choice:

- Part of each server is held back for the system. That's a quarter of the first 2 GB of memory and a twentieth of the rest.
- A server with an [almost full disk](help.md#the-disk-is-full) is only used if no other will do. With less than 2 GB free, nothing new starts there.
- What's already running stays, even if its server is too full.
- Jobs prefer a server with room, but run anyway if there isn't one.
- If an update has no room for an extra copy and other servers run the service too, the old copy stops first.

### GPUs

Install NVIDIA's driver and its [Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html) on each server that has GPUs, then restart Docker. The cluster then finds the GPUs by itself:

```toml
[services.model]
image = "acme/model"
port = 8000
gpus = 1
copies = 2
```

- Each copy gets whole GPUs that nothing else uses.
- Copies are [numbered](#numbered-copies), and `copies` has to be a fixed number.
- A copy stops before its new version starts, because both need the same GPU.
- A job needs its own `gpus`, even if it runs from a service. If none are free when it's due, that run fails.

## Health checks

A check tells the cluster whether a copy really works. Deploys and traffic both wait for it.

```toml
health = { http = "/healthz", start = "30s" }
```

- `http` asks for a page from outside the container, and any answer from 200 to 399 passes. It uses `port` unless you set `health.port`.
- `health = "bin/check"` runs a command inside the container instead.

| Setting | Default | |
| --- | --- | --- |
| `interval` | `10s` | How often to check |
| `timeout` | `5s` | How long to wait for an answer |
| `retries` | `3` | How many failures in a row count |
| `start` | | How long after starting that failures are ignored. Set it for anything slow to warm up |

A copy that stops working is restarted after about ten seconds, and one that never worked after a minute. If it keeps failing, restarts get further apart.

### Pausing traffic

Sometimes a copy is fine but shouldn't get visitors, like while it loads a cache. Add a second check for that:

```toml
health = { http = "/healthz" }
ready = { http = "/ready", interval = "2s" }
```

A copy that fails `ready` gets no new connections until it passes, but is never restarted for it. Open connections stay open. It takes the same settings as `health`, and a deploy waits for both.

**If every copy fails `ready`, nothing answers.** Don't let it depend on something they all share, like a database, unless an error is worse than a slow page.

## Stopping and updating

| Setting | What it does |
| --- | --- |
| `stop_timeout` | How long it gets to finish before it's killed |
| `stop_signal` | The signal it's sent to stop |
| `surge` | Set it to `false` to stop the old copy before the new one starts. Normally both run for a moment |
| `rollout` | [Tries a new version on some visitors first](deploys.md#trying-a-version-on-some-visitors-first) |

When a server runs several copies, they're replaced a few at a time.

## Numbered copies

Some services need to know which copy they are, like a bot that splits its work into shards. With `numbered = true`, each copy gets `INNOS_COPY`, counting from 0, and `INNOS_COPIES`, the total:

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

Add helpers that run next to every copy, like a proxy, under `with`:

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

They start, stop, move and scale with their copy, and reach each other at `localhost`. A copy only gets traffic while all of them are healthy.

**`first = true` runs a container to the end before the copy starts.** If there are several, they run one at a time in the order of their names. If one fails, the old version stays. It runs for every new copy, so use [a job](jobs.md) for something that should happen once per deploy, like a migration.

- They take the same settings as any container, and get the service's secrets and databases.
- `scratch` is a folder that a copy's containers share. It's deleted with the copy.
- To share one of the service's `volumes`, list it in both.
- `memory` and `cpus` are for each container. `needs` and placement count them together.

To run something in one of them, use `inn os exec api --part proxy`.

## What services are allowed to do

- A service can't see or change the cluster, unless you give it [the API](api.md) with `api`.
- Services can't gain privileges after they start, and run without the `NET_RAW`, `MKNOD` and `AUDIT_WRITE` capabilities.

To take away the other capabilities too, list only the ones it needs:

```toml
capabilities = ["NET_BIND_SERVICE"]
```

Most programs are fine with `capabilities = []`. If one won't start that way, its log usually says what it was refused.

## Logs

Read them under Logs on a service's page in Deploy, or from your computer:

```sh
inn os logs api -f
inn os logs api --since 1h
```

In Deploy, new lines appear as they're written. Scroll up to stop following them, and choose **Jump to latest** to start again. You can search the lines that have loaded, and put `-` before a word to hide the lines that have it.

The cluster keeps seven days of logs, up to 4 GB on each server. Other servers have copies, so you can read them even when a server is down. You can change both limits in the cluster's file:

```toml
[logs]
keep = "30d"
space = "20g"
```

`keep` can be up to 90 days. `space` includes the copies a server holds for others, and the oldest logs go first.

### Sending them somewhere else

The cluster can send every new line to a log service that takes OpenTelemetry over HTTP:

```toml
[logs.send]
url = "https://logs.example.com/v1/logs"
headers = { Authorization = "Bearer ${LOGS_TOKEN}" }
```

Use the full address, including the path, and put the token in the server vault. Each line says which service, project, container and server it's from.

If the log service is down, sending continues from where it stopped once it's back, as long as the lines are still kept. You get an [alert](alerts.md) after ten minutes.
