# Terraform

The [innatical/innos provider](https://github.com/innatical/terraform-provider-innos) manages a cluster from Terraform or OpenTofu. Make a developer token in **Settings > Developer**, then:

```hcl
provider "innos" {
  server = "https://homelab.innatical.cloud"
}

resource "innos_deployment" "main" {
  source = file("innos.toml")
}
```

A plan asks the cluster what would change, and an apply waits until it's done.

| Name | What it manages |
| --- | --- |
| `innos_deployment` | [The deploy file](deploy-file.md). You can also write it in HCL with `provider::innos::toml({ ... })` |
| `innos_service_secret` | A service's secrets |
| `innos_tailnet_service` | Tailnet services |
| `innos_project_token` | Project tokens |
| `innos_database_login` | A database's logins. This one is a data source |

- **Applying a deployment turns git off**, because a cluster deploys from only one of them.
- Destroying it leaves everything running unless you set `remove_on_destroy = true`.
- It can't manage servers, people or backups, on purpose.

## Making the servers too

New servers can form a cluster by themselves the first time they start. Write `/etc/innos/config.json` on each before you install, and give them all the same random secret of at least 32 characters.

The first one makes the cluster:

```json
{ "cluster_advertise": "10.30.0.2:8091", "cluster": { "name": "prod", "secret": "<secret>" } }
```

The others join it at its private address, in any order:

```json
{ "cluster_advertise": "10.30.0.3:8091", "cluster": { "secret": "<secret>", "join": "10.30.0.2:8091" } }
```

**Anyone with the secret can add a server**, so make the file readable only by root. If you ever remove a server, the secret changes, and new ones need a join token from Settings.

The first server can also set up the parts below, so nobody has to click through anything.

### An owner and a token

```json
{
  "cloud": { "owner": "you@example.com", "address": "prod" },
  "developer_token": "innd_<at least 32 random characters>"
}
```

The owner gets an email with a link that only their innaticalID can approve. They're then the cluster's admin, and it answers at `prod.innatical.cloud`. The link lasts a week, and a new one is sent if it runs out.

The token works right away.

### Backups

```json
{
  "backups": {
    "endpoint": "https://<account>.r2.cloudflarestorage.com",
    "bucket": "prod-backups",
    "access_key": "<access key ID>",
    "secret_key": "<secret access key>",
    "key": "<64 hex characters>"
  }
}
```

**`key` is also the recovery key, so keep a copy outside the cluster.** Terraform can make one with `random_bytes`. If you leave it out, the server makes its own and Settings can show it to you.

A new cluster with the same bucket and key can restore the old one's backups. Add `region`, `prefix` or `path_style` if your storage provider needs them.

All of this is only read once, so change it in Settings afterwards.

### Secrets

```json
{ "secrets": { "DIGITALOCEAN_TOKEN": "<token>" } }
```

These go into the server vault when the cluster is created, so the first deploy can already use [cloud disks](deploy-file.md#cloud-disks) or add servers. A secret that's already there keeps its value.

### Alerts

```json
{ "alert_webhook": "https://discord.com/api/webhooks/<id>/<token>" }
```

This sets the [alert webhook](alerts.md), so you hear about problems from the start. It's only read once too.
