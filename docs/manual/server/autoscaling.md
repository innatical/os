# Autoscaling

A cluster can run more copies of a service when it's busy. With a cloud account, it can also add servers for them and delete those when it's quiet.

## Copies

Give `copies` a range:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
cpus = 1
copies = { min = 2, max = 10, cpu = "70%" }
```

The cluster adds or removes copies to stay near a target. You can choose from four:

| Target | What it measures |
| --- | --- |
| `cpu` | How busy each copy is on average, as a share of its `cpus`, or of one core without a limit |
| `memory` | The same for its `memory` limit |
| `requests` | [Requests a second](#requests) for each copy |
| `metric` | [A number of your own](#a-number-of-your-own) |

Without a target, it's 70% of the processor. With several, the one that asks for the most copies counts.

This only works for your own services, not for store services or databases.

### Requests

```toml
copies = { min = 2, max = 10, requests = 100 }
```

The cluster averages what comes in through the service's domains over the last minute. Requests from your other services aren't counted.

### A number of your own

A service can report how much work it has in the Prometheus format, like the length of a queue:

```toml
[services.worker]
image = "ghcr.io/acme/worker:2.1"
background = true
copies = { max = 8, metric = { port = 9100, name = "queue_depth", target = 50, shared = true } }
```

| Setting | What it does |
| --- | --- |
| `name` | The number to read. Add labels to pick one series, like `'queue_depth{queue="mail"}'`. Series that match are added up |
| `target` | How much each copy should have |
| `path` | Where the service reports it, `/metrics` if you leave it out |
| `port` | The port to ask, the service's own if you leave it out |
| `shared` | Set it to `true` when every copy reports the same number for the whole service, like the length of a queue. Otherwise the copies are added up |

Use a number that goes up and down, not one that only counts up.

### Sleeping when it's quiet

With `min = 0`, the last copy stops when nothing has used the service for a while:

```toml
[services.reports]
image = "ghcr.io/acme/reports:1.2"
background = true
port = 3000
domains = ["reports.acme.com"]
copies = { min = 0, max = 5, requests = 50, idle = "15m" }
```

`idle` is how long it has to be quiet, from a minute to 24 hours. It's 15 minutes if you leave it out.

The next request or connection wakes it up and waits up to 90 seconds for the first copy. That works from its domains, your other services, `public` ports and `inn os forward`.

- **Don't use it for a service that works on its own**, like one that reads from a queue, because nothing would wake it up.
- It needs a `port` and `background = true`, and can't have volumes, a `rollout` or UDP ports.
- An open connection that sends nothing doesn't keep it awake.
- A version you deploy while it sleeps only starts at the next request, which may also wait for the image to download.

### When it changes

Copies are added after a minute over the target and removed after five minutes under it, because traffic often comes back. If the cluster can't read a number, it keeps the copies you have.

## Servers

With a `[servers]` section, the cluster makes more servers when there are more copies than servers, or when a service is [waiting for room](deploy-file.md#choosing-a-server):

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

**`max` also limits what this can cost you**, so work out the price of that many servers first.

Put the keys for your cloud in the server vault:

| Cloud | Section | Secrets |
| --- | --- | --- |
| DigitalOcean | `[servers.digitalocean]` with `region`, `size`, and optionally `vpc`, `tags`, `ssh_keys`, `image` | `DIGITALOCEAN_TOKEN` |
| AWS | `[servers.aws]` with `region`, `size`, and optionally `subnet`, `security_groups`, `key_name`, `disk`, `image` | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` |
| Google Cloud | `[servers.google]` with `zone`, `size`, and optionally `project`, `network`, `subnet`, `tags`, `disk`, `image` | `GOOGLE_CREDENTIALS`, a service account key |
| Azure | `[servers.azure]` with `subscription`, `resource_group`, `location`, `size`, `subnet`, and optionally `network_security_group`, `ssh_key`, `disk`, `image` | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` |

On AWS, the key also needs `ec2:DescribeInstanceTypes`, so the cluster knows how much fits on a new server.

**New servers have to be able to reach your existing ones.** The simplest way is to run the cluster in the same cloud network and allow traffic between its servers. If a new server hasn't joined after 30 minutes, the cluster deletes it and tries again later. The network is almost always the reason.

- New servers run Debian 12 and join by themselves. They never vote or become the primary.
- `min` and `max` only count servers that the cluster made, and it never deletes one you added yourself.
- `labels = { pool = "extra" }` gives the new servers [labels](clusters.md#zones-and-labels).
- A service that uses `on` only gets a new server if that server would match.
