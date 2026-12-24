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

`cpu` is how busy each copy should be on average, as a share of its `cpus`, or of one core if it has no limit. `memory` works the same way with the service's `memory` limit. If you set neither, the target is 70% of the processor.

Copies are added after a minute over the target and removed after five minutes under it. It's quicker to add than to remove on purpose, because traffic that has just dropped often comes back.

This only works for your own services. Store services and databases keep the number you give them.

## Servers

Copies can only grow to the number of servers you have. With a `[servers]` section, the cluster makes more:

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

`min` and `max` only count servers that the cluster made. It never deletes one you added yourself. `max` is also the most it can cost you, so work out what that many servers would come to before you set it.

New servers run Debian 12. They install innaticalOS when they first start and join by themselves. They never vote or become the primary, so they can come and go without the cluster having to care.

Put the keys for your cloud in the server vault:

| Cloud | Section | Secrets |
| --- | --- | --- |
| DigitalOcean | `[servers.digitalocean]` with `region`, `size`, and optionally `vpc`, `tags`, `ssh_keys`, `image` | `DIGITALOCEAN_TOKEN` |
| AWS | `[servers.aws]` with `region`, `size`, and optionally `subnet`, `security_groups`, `key_name`, `disk`, `image` | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` |
| Google Cloud | `[servers.google]` with `zone`, `size`, and optionally `project`, `network`, `subnet`, `tags`, `disk`, `image` | `GOOGLE_CREDENTIALS`, a service account key |
| Azure | `[servers.azure]` with `subscription`, `resource_group`, `location`, `size`, `subnet`, and optionally `network_security_group`, `ssh_key`, `disk`, `image` | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` |

The new servers have to be able to reach your existing ones. The simplest way is to run the cluster in the same cloud network and let that network's firewall allow traffic between them. If a new server hasn't joined after 30 minutes, the cluster deletes it and waits before trying again, and the network is almost always the reason.
