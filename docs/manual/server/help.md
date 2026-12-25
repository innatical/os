# When something goes wrong

Look at control center first. If the server already knows what's wrong, it says so there.

## You can't open the server

Start with whether the server itself is up. If you can ssh into it, run:

```sh
systemctl status innos
journalctl -u innos -n 100
```

If innaticalOS is running and the page still won't load, the way you reach it is the problem. Try it from the same network, at the server's own address. If that works, look at innaticalCloud or Tailscale.

During setup, check for a firewall on port 8090.

## A service won't start

Open it and read its log, because the reason is nearly always near the end. The usual ones are a missing secret, a wrong setting, or no space left on the disk.

If it broke after an update, go back to the version before and restore the backup that was made just before it.

## A deploy is stuck

Deploy says what it's waiting for. It's normally one of these:

- a secret that hasn't been set,
- a health check that never passes, often because the service listens on another port or needs a longer `start`,
- a [migration](jobs.md) that failed.

Your services keep running on the old version in the meantime, so there's no need to hurry.

## The disk is full

You get an [alert](alerts.md) when a server's disk is almost full, which is at 85%, or with less than 40 GB free on a big disk. **Settings > Servers** shows how full each one is.

Old images are removed for you. One that a service or job used goes a week after its last use, and anything that's still in the deploy file stays. When the disk is almost full, images go an hour after their last use instead, starting with the oldest, until there's room again. Images you downloaded yourself are left alone. If you go back to a version whose image is gone, it's downloaded or built again.

If that isn't enough, open **Stats** and look at **Storage**. If backups are taking the space, keep fewer of them on the server and more in a bucket. For a busy database, lower its [`rewind`](backups.md).

## A server in the cluster is offline

You don't have to do anything right away. Its services move by themselves, and **Settings > Servers** shows whether the cluster still has a majority. When the server comes back, it catches up on its own.

If it's gone for good, remove it in Settings so that it no longer counts towards the majority, then add a new one.

## You've locked yourself out

Another admin can add you again. If there isn't one, you can still get in over ssh. `sudo inn os use-local` lets you reach a server without innaticalCloud.

## Telling us

If you've found a bug, please [open an issue](https://github.com/innatical/os/issues). Say what you did, what you expected and what happened instead, and add the lines from `journalctl -u innos` around that time. Read them before you post them, in case there's something private in there.
