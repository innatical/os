# Running innatical OS on a server

## Install

```sh
curl -fsSL https://innatical.cloud/install | sudo sh
sudo inn os setup-code
```

To install your own build, run `sudo sh install.sh target/release/innos`. The installer adds Docker if it's missing on most common distributions.

Open `http://<your server>:8090` and enter the code. Then either:

- Link innatical Cloud to get your own address and sign in with your innatical ID.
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

## Configure

Settings are optional and go in `/etc/innos/config.json`:

```json
{
  "listen": "0.0.0.0:8090",
  "data_dir": "/var/lib/innos",
  "docker_socket": "/var/run/docker.sock",
  "api_url": "https://api.innatical.com",
  "desktop_url": "https://cloud.innatical.com/desktop",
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

## Autoscaling

A cluster can change how many copies of your own services run, and with a cloud account it can add and remove servers too. Both are set in the deploy file.

### Copies

Give `copies` a range instead of a number, and the cluster adds copies when they're busy and removes them when they're quiet:

```toml
[services.web]
image = "ghcr.io/me/web:1.4"
cpus = 1
copies = { min = 2, max = 10, cpu = "70%" }
```

`cpu` is how busy each copy should be on average, measured against its `cpus` limit or one core if it has none. `memory` works the same way against its `memory` limit. With neither, the target is 70% CPU. The cluster adds copies after a minute over the target and removes them after five minutes under it. Store apps and databases keep a fixed number of copies.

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

New servers run Debian 12, install innatical OS when they first start, and join the cluster on their own. They never vote in the cluster and never become the primary, so they can come and go safely. The cluster moves copies off a server before deleting it, and it never deletes a server it didn't make.

The cluster reads your cloud keys from the server vault:

| Cloud | Section | Secrets |
| --- | --- | --- |
| DigitalOcean | `[servers.digitalocean]` with `region`, `size`, and optionally `vpc`, `tags`, `ssh_keys`, `image` | `DIGITALOCEAN_TOKEN` |
| AWS | `[servers.aws]` with `region`, `size`, and optionally `subnet`, `security_groups`, `key_name`, `disk`, `image` | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` |
| Google Cloud | `[servers.google]` with `zone`, `size`, and optionally `project`, `network`, `subnet`, `tags`, `disk`, `image` | `GOOGLE_CREDENTIALS` (a service account key) |
| Azure | `[servers.azure]` with `subscription`, `resource_group`, `location`, `size`, `subnet`, and optionally `network_security_group`, `ssh_key`, `disk`, `image` | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` |

New servers have to reach the cluster at the addresses its servers advertise, so run the cluster in the same cloud network you give the new servers, and let that network's firewall allow traffic between them. If a server doesn't join within 30 minutes, the cluster deletes it and waits before trying again.
