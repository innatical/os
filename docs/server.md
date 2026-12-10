# Running innatical OS on a server

## Install

```sh
curl -fsSL https://innatical.cloud/install | sudo sh
sudo inn os setup-code
```

To install your own build ([how to build](development.md#build)), run `sudo sh install.sh target/release/innos` instead.

This installs Docker and the Compose plugin if they're missing, and leaves a working Docker alone. Docker can be installed on Debian, Ubuntu, Fedora, RHEL, CentOS Stream, Rocky, AlmaLinux, Oracle Linux, Arch, openSUSE and most distributions based on Debian, Ubuntu or Arch. Anywhere else with systemd, install Docker with the Compose plugin first.

Open `http://<your server>:8090` from the same network and enter the code. Then either:

- Link innatical Cloud. You get your own address and sign in with your innatical ID. There's no local password, and plain HTTP is turned off.
- Run it on your own. It switches to HTTPS with a self-signed certificate, which you can check against `sudo inn os fingerprint` before creating your account.

If Cloud is ever unreachable, `sudo inn os use-local` switches you back to local HTTPS. `sudo inn os use-cloud` switches back to Cloud, or, if the server isn't linked yet, starts setup again so you can link it.

### From your computer

If you can reach the server over ssh, you can install and set it up without opening any ports. On macOS or Linux, get `inn` for your computer and point it at the server:

```sh
curl -fsSL https://innatical.cloud/install | sh -s -- --client
inn os install user@server
```

On a Mac, `--client` isn't needed. The server can be anything ssh accepts, including a Host from `~/.ssh/config`. If the server can't download releases itself, add `--archive innos-linux-x86_64.tar.gz` to upload one from your computer.

It asks for your sudo password once if it needs it, runs the installer, then opens setup in your browser through an ssh tunnel with the setup code filled in. If you set it up on your own, it checks the server's certificate before opening the HTTPS page.

Later, `inn os connect user@server` opens the same tunnel to a server that's already installed. Keep it running while you use the page. The tunnel needs `AllowTcpForwarding` in the server's sshd, which is on by default.

## Update

```sh
sudo inn os update            # on the server
inn os update user@server     # from your computer, over ssh
```

Either way installs the newest release. Add `--beta` to include pre-releases, or `--version 26.50.0-beta.1` to pick one. `inn os versions` lists releases, and `inn os versions --beta` includes pre-releases. It won't install a version older than the one running, because an older version may not start on a database a newer one has changed. Add `--force` to do it anyway, or to reinstall the same version. Versions innatical has withdrawn can't be installed at all.

If the new version doesn't start, the installer puts the previous one back.

## Configure

Optional, in `/etc/innos/config.json`:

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

Set `listen` to `null` to stop listening on the network. With `desktop_user` set, innos also answers root on `/run/innos/admin.sock` (`admin_socket`) and the desktop shell on root-only sockets in `/run/innos/seat` (`seat_dir`), which systemd connects to for it.

## Files

The Files app shows the whole server, starting at `files_root`. When that's `/`, admins can freely use their home folder and drives, but have to confirm before opening anything else, like system folders or other people's homes. Over WebDAV those stay closed. Deleted items go to a trash in the data folder for 30 days. New files and folders get the owner of the folder they're made in.

To open them from your computer, make a password for it in the Files app, then connect over WebDAV to `https://<your address>/files`:

- Mac: in Finder, choose Go > Connect to Server.
- Windows: in File Explorer, choose Map network drive.
- Linux: open `davs://<your address>/files` in your file manager.

The user name is your innatical ID email, or your account name if you run the server on your own. Each password works until you remove it, and can change any file on the server, so treat it like the admin account. Over innatical Cloud, transfers are speed limited and videos over 16 MB don't open; at home, use `local.<your address>` instead.
