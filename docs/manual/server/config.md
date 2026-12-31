# The config file

Almost everything is in Settings. What a server has to know before that goes in `/etc/innos/config.json`. The file and everything in it are optional.

| Setting | Default | What it does |
| --- | --- | --- |
| `listen` | `"0.0.0.0:8090"` | Where setup is served. `null` stops listening on the network. |
| `listen_local` | `"0.0.0.0:443"` | Where the control panel is served on your own network |
| `lan_ip` | `null` | The server's address at home, if it guesses wrong |
| `direct_connections` | `true` | Lets signed-in browsers [connect straight to this server](reaching.md#direct-connections) |
| `metadata_for_services` | `false` | Lets services reach the [cloud's metadata address](security.md#on-a-cloud-server) |
| `server_ports_for_services` | `false` | Lets services reach the [servers' SSH and cluster ports](security.md#what-services-can-reach) |
| `data_dir` | `"/var/lib/innos"` | Where services and their data are kept |
| `files_root` | `"/"` | The folder that Files calls Machine |
| `docker_socket` | `"/var/run/docker.sock"` | How to reach Docker |
| `witness` | `false` | Makes this server [only vote](clusters.md) |
| `entry` | `false` | Makes this server an [entry](domains.md) without open ports, for tunnels |
| `entry_ports` | `false` | Makes it an entry that listens on ports 80, 443 and the services' public ports |
| `zone` | `null` | The [zone](clusters.md#zones-and-labels) this server is in |
| `labels` | `{}` | Its [labels](clusters.md#zones-and-labels), like `{ "ssd": "true" }` |

There are also settings for [building a cluster without clicking](terraform.md).

Restart innaticalOS after you change the file:

```sh
sudo systemctl restart innos
```

**A typo in a setting's name stops it from starting.** `journalctl -u innos` says which one it is.
