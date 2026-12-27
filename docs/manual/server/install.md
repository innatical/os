# Installing on a server

innaticalOS installs on top of the Linux you already have. You need a 64-bit x86 or ARM machine with systemd. Docker is added for you on most common distributions.

1. Run this on the server. The second command prints a code.

   ```sh
   curl -fsSL https://innatical.cloud/install | sudo sh
   sudo inn os setup
   ```

2. Open `http://<your server>:8090` and enter the code.
3. Choose how you'll reach the server:

| Choice | What you get |
| --- | --- |
| **Use innaticalCloud** | An address that works from anywhere. You sign in with your innaticalID |
| **Set it up on your own** | A server on your own network, with a username and password |
| **Join a cluster** | A link to servers you already run |

You can switch between the first two later. [Reaching your server](reaching.md) compares them.

If the page doesn't load, a firewall is probably blocking port 8090. The installer shows the command that opens it when it finds one.

## On your own

Your browser warns you the first time, because the server made its own certificate. Before you type a password, check that it's really your server. Run this on it, and compare the result with the SHA-256 fingerprint in your browser:

```sh
sudo inn os fingerprint
```

## From your own computer, over ssh

This way you don't have to open any ports. Run it on your computer:

```sh
curl -fsSL https://innatical.cloud/install | sh -s -- --client
inn os install user@server
```

It installs innaticalOS and opens the setup page through ssh. To open that page again, run `inn os setup user@server`.

If the server can't download releases, send it one with `--archive <file>`.

## Updating

Go to **Settings > Updates**, or run one of these:

```sh
sudo inn os update            # on the server
inn os update user@server     # from your computer
```

If the new version doesn't start, the previous one comes back by itself.

- `--version <version>` picks a release.
- `--beta` includes unfinished ones.
- `--force` lets you go back to an older version. Make a backup first, because the older version may not understand the newer one's data.

The Linux underneath has [updates of its own](updates.md).
