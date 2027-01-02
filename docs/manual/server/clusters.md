# Clusters

Servers in a cluster share their settings, people, secrets and services. When one goes offline, the others take over what it was running.

You need Pro for this, which you can switch to in **Settings > Updates**.

## How many servers

**Use three.** A cluster needs a majority to make decisions, so three keep working when one is offline. Two are no safer than one, because when either is gone, the other has to stop and wait.

![Two servers run services and a witness votes. When one server goes offline, the other takes over because the witness agrees.](../images/cluster.webp)

If you only want two servers doing real work, make the third a **witness**. It votes and doesn't run any services, so the cheapest machine will do. Choose **Make witness** in its **⋯** menu in **Settings > Servers**, or put `"witness": true` in its [config file](config.md) before you install. It can also be the [entry](domains.md) that visitors arrive at, which passes them on to the other two.

You can add more servers when you need room. We test with 1,000 copies on 50 servers.

A busy service can't stop a server from voting. innaticalOS keeps some memory for itself, which is 192 MB on a server with 1 GB and never more than 1 GB, and it goes first when the processor is busy. If everything else together needs more than what's left, Linux stops one of those programs instead.

## Starting one

1. On your first server, open **Settings > Servers** and choose **Start a cluster**.
2. Install innaticalOS on the next server and run `sudo inn os setup` there to get its code.
3. Back on the first, enter its address and the code under **Add a server**.

![A cluster of three in Settings, with one server marked as a witness and a form to add another](../images/server-servers.webp)

If the first server can't reach the new one, the same dialog has a command to run there instead.

Servers talk to each other on port 8091, so keep them on the same network or join them with a VPN.

## Renaming a server

A server is called by its hostname. Change it on that server, and the cluster and [Tailscale](tailscale.md) use the new name within a minute:

```sh
sudo hostnamectl set-hostname tower
```

Its tailnet address changes too, so update anything that connects to the old one. If a [deploy file](deploy-file.md#choosing-a-server) puts services on it by name, change the name there as well.

## The primary

If one server is much better than the others, make it the **primary**. The cluster prefers it as its leader and for database writes. You don't need one if they're all alike.

Services still go wherever there's [the most room](deploy-file.md#choosing-a-server), unless you set `on = "primary"`.

## Zones and labels

- A **zone** is a group of servers that tend to fail together, like the ones in one building. The cluster [spreads copies over zones](deploy-file.md#zones-labels-and-processors). Servers on DigitalOcean, AWS, Google Cloud and Azure know their own.
- **Labels** are notes of your own, like `ssd=true`. Services can ask for them when they choose where to run.

Choose **Labels and zone** in a server's **⋯** menu in **Settings > Servers** to set both, or run:

```sh
inn os cluster label tower zone=garage ssd=true
inn os cluster label tower --remove ssd
```

You can also put `zone` and `labels` in the [config file](config.md) before you install. What you set in Settings wins.

## When a server goes offline

| What was running there | What happens |
| --- | --- |
| A service without volumes | It starts on another server after a minute |
| A service on a [cloud disk](deploy-file.md#cloud-disks) | It starts on another server after two minutes, with all its data |
| A service with volumes | It's restored from its latest backup after ten minutes |
| A database with a standby | The standby takes over in about eight seconds |
| A database with one copy on a [cloud disk](databases.md#on-cloud-disks) | It starts on another server after two minutes, with everything it had saved |
| Any other database with one copy | It waits for its server. If that never comes back, restore a backup on another server |

**A service with volumes loses what it saved since its last backup**, which can be a whole day. To lose less, [back it up more often](deploy-file.md#keeping-data).

When the server is back, nothing on it starts until the cluster confirms it still belongs there. What moved away stays stopped, and a database that was taken over starts read-only. If the server can't reach the others for a minute, its services start anyway, but a database that has a copy elsewhere stays read-only.

Services only move where there's enough room, so leave some spare. You can change the times with `heal_after` in the [deploy file](deploy-file.md#where-it-runs).

![Deploy while a server is offline, listing which services are missing a copy and what happens next](../images/server-offline.webp)

## When servers run different versions

During an update, a deploy file that uses something new is refused until every server can read it. The message says which ones to update.

## Emptying a server

Do this before you open a server up, replace its disk or take it away. Choose **Empty** in its **⋯** menu in **Settings > Servers**. Everything on it moves to the others, and nothing new starts there until you choose **Use again**. Services with volumes stop while their data is copied.

On the command line, this waits until everything has moved and lists what hasn't:

```sh
inn os cluster empty tower
inn os cluster empty tower --off
```

These services stay:

- ones that the deploy file puts on that server or on the primary
- ones you installed yourself that aren't in the deploy file
- ones that don't fit on any other server
- ones that run on every server.

If the server is an [entry](domains.md), visitors still arrive there. Turn that off in **Deploy > Traffic** if they shouldn't.

## Removing a server

[Empty it](#emptying-a-server) first, then remove it in **Settings > Servers**. It goes back to running on its own.

## When most of the servers are gone

Without a majority, services keep running, but nothing moves or deploys until enough servers are back.

If they're never coming back, open one that's left and choose **Recover with only this server**. Only do this when the others really are gone. If one turns up later, it runs by itself.
