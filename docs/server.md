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
