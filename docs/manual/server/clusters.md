# Clusters

Servers in a cluster share their settings, people, secrets and services, and you can open any of them to manage all of them. When one goes offline, the others carry on and take over what it was running.

You need Pro for this, which you can switch to in **Settings > Updates**.

## How many servers

Use three. Decisions in a cluster are made by a majority, so three servers keep working when one is offline. Two are no safer than one, because when they lose touch, neither can tell which of them is cut off, and both have to stop and wait.

If you only want two servers doing real work, make the third a small one and turn it into a **witness**. A witness votes and does nothing else. It never runs services, databases or jobs and never holds backups, so the cheapest machine you can find will do. Choose **Make witness** next to it in **Settings > Servers**, or put `"witness": true` in its [config file](config.md) before you install.

![Two servers run services and a witness votes. When one server goes offline, the other takes over because the witness agrees.](../images/cluster.webp)

You can add more when you need the room. We test that the cluster can place 1,000 copies on 50 servers. One server can run hundreds of services, as long as it has the memory for them.

## Starting one

1. On your first server, open **Settings > Servers** and choose **Start a cluster**.
2. Install innaticalOS on the next server and run `sudo inn os setup` there to get its code.
3. Back on the first, choose **Add a server** and enter its address and the code.

![A cluster of three in Settings, with one server marked as a witness and a form to add another](../images/server-servers.webp)

The new server doesn't need setting up in a browser. If the first server can't reach it, the same dialog has a command to run on the new one instead.

Servers talk to each other on port 8091, so keep them on the same network or join them with something like a VPN.

## The primary

You can make one server the **primary**, which the cluster prefers as its leader and for database writes. That's useful when one machine is much better than the others. If they're all alike, you don't need one.

It isn't preferred for anything else. Services go wherever there's [the most room](deploy-file.md#choosing-a-server), unless you set `on = "primary"`.

## Zones and labels

A **zone** is a group of servers that tend to fail together, like the ones in one building or one part of a cloud. The cluster [spreads copies over zones](deploy-file.md#zones-labels-and-processors), so losing one doesn't take every copy with it. Servers on DigitalOcean, AWS, Google Cloud and Azure know their own zone.

**Labels** are notes of your own, like `ssd=true`, that services can ask for when they choose where to run.

Choose **Labels** next to a server in **Settings > Servers** to set both, or use the command line:

```sh
inn os cluster label tower zone=garage ssd=true
inn os cluster label tower --remove ssd
```

You can also put `zone` and `labels` in a server's [config file](config.md) before you install. What you set in Settings counts over that.

## When a server goes offline

- A service without volumes starts on another server after a minute.
- A service with volumes is restored from its latest backup after ten minutes. It waits longer because anything saved since that backup is left behind on the server that's offline, and most servers come back within ten minutes. Backups run once a day by default, so this can be up to a day of changes. For less, [back it up more often](deploy-file.md#keeping-data).
- A service on a [cloud disk](deploy-file.md#cloud-disks) starts on another server after two minutes, with everything it had saved.
- A database with a standby switches to it in about eight seconds.
- A database without one waits for its server to come back. If it never will, restore the database from a backup on another server.

Services only move to servers with enough room for them. Leave some spare, or whatever doesn't fit waits until the server is back.

You can change these times for each service with `heal_after` in the [deploy file](deploy-file.md).

![Deploy while a server is offline, listing which services are missing a copy and what happens next](../images/server-offline.webp)

## When servers run different versions

During an update, some servers have the new version before others. A deploy file that uses something new is refused until every server can read it, and the message says which ones to update.

## Emptying a server

Before you open up a server, replace its disk or take it away, choose **Empty** next to it in **Settings > Servers**. Its services, databases and jobs move to the others, and nothing new starts on it. Services with volumes stop for as long as it takes to copy them. **Use again** lets it run services again.

On the command line, this waits until everything has moved and lists what hasn't:

```sh
inn os cluster empty tower
inn os cluster empty tower --off
```

Some things stay:

- a service that the deploy file puts on that server or on the primary
- a service you installed yourself and that isn't in the deploy file
- a service that doesn't fit on any other server
- a service that runs on every server.

If the server is an [entry](domains.md), visitors can still arrive there. Turn that off in **Deploy > Traffic** if they shouldn't.

## Removing a server

[Empty it](#emptying-a-server) first, then remove it in **Settings > Servers**. It goes back to running on its own.

## When most of the servers are gone

Without a majority, a cluster can't change anything. What's still running keeps running, but nothing moves or deploys until enough servers are back.

If they're never coming back, open one that's left and choose **Recover with only this server**. Only do this when the others really are gone. If one turns up later, it finds that the cluster carried on without it and runs by itself.
