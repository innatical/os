# When something goes wrong

Look at control center first. If the server knows what's wrong, it says so there.

## You can't open the server

If you can ssh into it, check that innaticalOS is running:

```sh
systemctl status innos
journalctl -u innos -n 100
```

If it is, open the server's own address from the same network. If that works, the problem is innaticalCloud or Tailscale.

During setup, check for a firewall on port 8090.

## Videos or screens don't open

Over innaticalCloud, these need a [direct connection](reaching.md#direct-connections) between your browser and your server.

- Make sure you're signed in with your innaticalID. For a service that's open to anyone, add `/_innos/sign-in` to its address.
- Try another network, like your phone's hotspot. Some work and school networks block direct connections.
- Use a browser instead of the service's own app.

## A service won't start

Open it and read the end of its log. The usual reasons are a missing secret, a wrong setting or a full disk.

If it broke after an update, go back to the version before and restore the backup that was made just before it.

## A deploy is stuck

Deploy says what it's waiting for. Your services keep running on the old version meanwhile. It's normally one of these:

- a secret that hasn't been set,
- a health check that never passes, often because the service listens on another port or needs a longer `start`,
- a [migration](jobs.md) that failed.

## The disk is full

You get an [alert](alerts.md) when a disk is 85% full, or has less than 40 GB free if it's a big one. **Settings > Servers** shows how full each server is.

To make room:

- Open **Stats** and look at **Storage** to see what's using it.
- Keep fewer backups on the server and more in a bucket.
- Lower [`rewind`](backups.md#in-the-deploy-file) for a busy database.

Old images are removed for you a week after their last use, or an hour after when the disk is almost full. Images in the deploy file and ones you downloaded yourself stay. If you go back to a version whose image is gone, it's downloaded or built again.

## A server in the cluster is offline

You don't have to do anything right away. Its services [move by themselves](clusters.md#when-a-server-goes-offline), and it catches up when it comes back.

If it's gone for good, remove it in **Settings > Servers** so it no longer counts towards the majority. Then add a new one.

## You've locked yourself out

Another admin can add you again. If there isn't one, use ssh.

If the server was set up with innaticalCloud and you turned off access from it, this turns access back on:

```sh
sudo inn os cloud on
```

If you can't use innaticalCloud at all, this changes the server to its own accounts and passwords:

```sh
sudo inn os cloud off
```

Changing how a server was set up is only for getting back in, so it asks you to type the server's name first. Your services and data stay as they are. In a cluster, run it on every server.

## Telling us

Please [open an issue](https://github.com/innatical/os/issues). Say what you did, what you expected and what happened instead.

Add the lines from `journalctl -u innos` around that time, but check them for anything private first.
