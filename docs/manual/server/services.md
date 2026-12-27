# Installing services

Open **Apps**, pick something and choose **Install**. In a cluster, you can also choose which server it goes on.

![A service in the store, with its version, the server it goes on and an Install button](../images/server-app.webp)

The first install can take a few minutes, and you can close the window meanwhile. The service appears on your home screen when it's ready.

## Looking after them

In **Settings > Services** you can stop, restart, change, move or remove a service. Changing a setting restarts it.

![Services in Settings, each with buttons to stop, restart, share, move and remove it](../images/server-services.webp)

Removing a service keeps its data and backups unless you ask to delete those too. If you install it again, it picks up where it left off.

## Updates

The store offers a new release once it's a week old, because problems tend to turn up in the first few days. You can pick a newer one yourself.

You can pick an older one too, but back up first. It may not be able to read data that the newer version has changed.

## Who can open a service

Without innaticalCloud, anyone on your network can open a service, so its own sign-in is what protects it.

With innaticalCloud, only you can open it until you share it. Its page in Settings has these choices:

- **Access** lists the people who can open it.
- **Open to anyone** removes the innaticalCloud sign-in, so only the service's own is left.
- **Allow on my home network** lets TVs and other devices at home use it without signing in.

## Services on a domain of their own

Some services need a public address, like a blog or a team chat. The store asks for a domain when you install them. Set up [an entry](domains.md) first.

## Bringing in what you already run

Services you run with Docker Compose are listed under **Found on this server** in **Settings > Services**. Choose **Bring in** to let innaticalOS run them.

They restart, usually within seconds, and their data stays where it is. If one doesn't start, the original comes back. Containers started without Compose can't be brought in.

To install something new from a Compose file, choose **Install service** on the same page. The store doesn't update services you add this way.
