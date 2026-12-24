# Installing on a server

innaticalOS installs on top of the Linux you already have. It needs a 64-bit machine with systemd, either x86 or ARM. It uses Docker, and adds it on most common distributions if it isn't there.

```sh
curl -fsSL https://innatical.cloud/install | sudo sh
sudo inn os setup
```

The second command prints a code. Open `http://<your server>:8090`, enter the code, and choose how you'll reach the server:

- **Use innaticalCloud** gives the server an address that works from anywhere, and you sign in with your innaticalID.
- **Set it up on your own** keeps it on your network, with a username and password.
- **Join a cluster** links it to servers you already run.

You can change your mind about the first two later, and [Reaching your server](reaching.md) compares them.

If the page doesn't load, a firewall is the usual reason. The installer tells you which command opens the port when it finds one.

## On your own

Your browser will warn you the first time, because the server made its own certificate and nobody else has vouched for it. That's expected, but check that you're talking to your own server before you type a password. Run this on the server and compare the result with the SHA-256 fingerprint your browser shows:

```sh
sudo inn os fingerprint
```

## From your own computer, over ssh

If you can ssh into the server, you don't have to open any ports. Install `inn` on your computer, then let it do the rest:

```sh
curl -fsSL https://innatical.cloud/install | sh -s -- --client
inn os install user@server
```

It installs innaticalOS and opens the setup page through an ssh tunnel. If you close the page too early, `inn os setup user@server` opens it again.

A server that can't download releases can be sent one with `--archive <file>`.

## Updating

Go to **Settings > Updates**, or run one of these:

```sh
sudo inn os update            # on the server
inn os update user@server     # from your computer
```

If the new version doesn't start, the previous one comes back by itself. `--version <version>` picks a particular release, and `--beta` includes unfinished ones.

Going back to an older version needs `--force`, and it may not work, because the newer version could have changed its database in ways the old one doesn't understand. Make a backup first.

Updating innaticalOS is separate from updating the Linux underneath it, which it can also [take care of](updates.md).
