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

`innos_deployment` holds [the deploy file](deploy-file.md). You can also write it in HCL with `provider::innos::toml({ ... })`. A plan asks the cluster what would change, and an apply waits until it's done.

A cluster deploys either from Terraform or from git, so applying this turns git off. Destroying it leaves everything running unless you set `remove_on_destroy = true`.

There are resources for a service's secrets (`innos_service_secret`), for tailnet services (`innos_tailnet_service`) and for project tokens (`innos_project_token`), and a data source for a database's logins (`innos_database_login`). Servers, people and backups are out of its reach on purpose.

## Making the servers too

New servers can form a cluster by themselves the first time they start, so one apply can build the whole thing. Write `/etc/innos/config.json` on each before you install, and give them all the same random secret of at least 32 characters.

The first one makes the cluster:

```json
{ "cluster_advertise": "10.30.0.2:8091", "cluster": { "name": "prod", "secret": "<secret>" } }
```

The others join it at its private address:

```json
{ "cluster_advertise": "10.30.0.3:8091", "cluster": { "secret": "<secret>", "join": "10.30.0.2:8091" } }
```

The order they start in doesn't matter, because the others keep trying until the first is up. The secret itself is never sent over the network, but anyone who has it can add a server, so make the file readable only by root.

After a server has joined, it ignores this setting. If you ever remove a server, the cluster's secret changes, and new ones need a join token from Settings instead.

### An owner and a token

The first server can set these up as well, so nobody has to click through anything:

```json
{
  "cloud": { "owner": "you@example.com", "address": "prod" },
  "developer_token": "innd_<at least 32 random characters>"
}
```

The owner gets an email with a link, and only their innaticalID can approve it. After that, the cluster answers at `prod.innatical.cloud` and they're its admin. The link lasts a week, and a new one is sent if it runs out. The token works right away.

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

`key` encrypts the backups and is also the recovery key, so keep a copy outside the cluster. Terraform can make one with `random_bytes`. If you leave it out, the server makes its own and Settings can show it to you. A new cluster with the same bucket and key can restore the old one's backups.

`region`, `prefix` and `path_style` are there if your storage provider needs them. All of this is only read once, so change it in Settings afterwards.

### Alerts

```json
{ "alert_webhook": "https://discord.com/api/webhooks/<id>/<token>" }
```

The first server can also set the [alert webhook](alerts.md), so you hear about problems from the start. This is only read once too, and you can change it in Settings.
