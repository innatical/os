# Autoscaling

A cluster can run more copies of a service when it's busy. If you give it a cloud account, it can add servers to put them on, and delete them when it's quiet.

## Copies

Give `copies` a range:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
cpus = 1
copies = { min = 2, max = 10, cpu = "70%" }
```

`cpu` is how busy each copy should be on average, as a share of its `cpus`, or of one core if it has no limit. `memory` works the same way with the service's `memory` limit. If you set no target at all, it's 70% of the processor. With more than one target, the one that asks for the most copies counts.

### Requests

`requests` is how many requests a second each copy should handle:

```toml
copies = { min = 2, max = 10, requests = 100 }
```

The cluster counts what comes in through the service's domains and averages it over the last minute. Requests from your other services aren't counted.

### A number of your own

A service can report how much work it has in the Prometheus format, and the cluster adds copies to keep that number near the target:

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

`idle` is how long it has to be quiet, from a minute up to 24 hours. If you leave it out, it's 15 minutes.

The next request or connection wakes it up and waits for the first copy, for up to 90 seconds. That works from its domains, from your other services, through `public` ports and with `inn os forward`. If you deploy a new version while the service sleeps, it isn't tried until then, so the first request may also wait for the image to download.

A connection that is open but sends nothing doesn't keep the service awake. A service that works on its own, like one that reads from a queue, shouldn't use this, because nothing would wake it up.

It needs a `port` and `background = true`, and it can't have volumes, a `rollout` or UDP ports.

### When it changes

If the cluster can't read a number it needs, it keeps the copies you have.

Copies are added after a minute over the target and removed after five minutes under it. It's quicker to add than to remove on purpose, because traffic that has just dropped often comes back.

This only works for your own services. Store services and databases keep the number you give them.

## Servers

Copies share the servers you have. With a `[servers]` section, the cluster makes more when there are more copies than servers, so each copy gets one of its own until it reaches `max`:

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

It also makes a server when a service is waiting for one with enough room, as long as a new server would be big enough. See [choosing a server](deploy-file.md#choosing-a-server).

Add `labels = { pool = "extra" }` to give the new servers [labels](clusters.md#zones-and-labels). A service that asks for a label, a zone or a processor with `on` only gets a new server when that server would have it.

`min` and `max` only count servers that the cluster made. It never deletes one you added yourself. `max` is also the most it can cost you, so work out what that many servers would come to before you set it.

New servers run Debian 12. They install innaticalOS when they first start and join by themselves. They never vote or become the primary, so they can come and go without the cluster having to care.

Put the keys for your cloud in the server vault:

| Cloud | Section | Secrets |
| --- | --- | --- |
| DigitalOcean | `[servers.digitalocean]` with `region`, `size`, and optionally `vpc`, `tags`, `ssh_keys`, `image` | `DIGITALOCEAN_TOKEN` |
| AWS | `[servers.aws]` with `region`, `size`, and optionally `subnet`, `security_groups`, `key_name`, `disk`, `image` | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` |
| Google Cloud | `[servers.google]` with `zone`, `size`, and optionally `project`, `network`, `subnet`, `tags`, `disk`, `image` | `GOOGLE_CREDENTIALS`, a service account key |
| Azure | `[servers.azure]` with `subscription`, `resource_group`, `location`, `size`, `subnet`, and optionally `network_security_group`, `ssh_key`, `disk`, `image` | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` |

The DigitalOcean token is also used for [cloud disks](deploy-file.md#cloud-disks), which work without a `[servers]` section.

On AWS, the key also needs `ec2:DescribeInstanceTypes`, so the cluster knows how much fits on a new server.

The new servers have to be able to reach your existing ones. The simplest way is to run the cluster in the same cloud network and let that network's firewall allow traffic between them. If a new server hasn't joined after 30 minutes, the cluster deletes it and waits before trying again, and the network is almost always the reason.
