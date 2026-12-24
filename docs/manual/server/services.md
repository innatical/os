# Installing services

Open **Apps**. Pick something, answer any questions it asks, and choose **Install**. The first install can take a few minutes while it downloads, and it carries on if you close the window.

![A service in the store, with its version, the server it goes on and an Install button](../images/server-app.webp)

When it's ready it appears on your home screen. In a cluster you can choose which server it goes on.

## Looking after them

**Settings > Services** lists everything that's installed. From there you can stop or restart a service, change its settings, move it to another server or remove it. Changing a setting restarts the service, because most programs only read their settings when they start.

![Services in Settings, each with buttons to stop, restart, share, move and remove it](../images/server-services.webp)

Removing a service keeps its data and backups unless you ask for those to go too. If you install it again later, it picks up where it left off.

## Updates

A new release has to be a week old before the store offers it. Problems in new versions tend to turn up in the first few days, and this way someone else finds them. If you need a release sooner, you can pick it yourself.

You can also choose an older version, but the service may already have changed its data into a form the old one can't read. Back it up first.

## Who can open a service

On a server that isn't linked to innaticalCloud, services open for anyone on your network, so whatever sign-in the service has is what protects it.

On a server that uses innaticalCloud, only you can open a service until you share it. Its page in Settings has these choices:

- **Access** lists the people who can open it.
- **Open to anyone** removes the innaticalCloud sign-in, so the service's own is all that's left.
- **Allow on my home network** lets TVs, casting and other devices at home reach it without signing in.

## Services on a domain of their own

Some services only work on a public address, like a blog or a team chat, and others are better with one, like media streaming. The store asks for a domain when you install them. You'll need [an entry](domains.md) first, which is a server that answers visitors from the internet.

## Bringing in what you already run

If the server already runs things with Docker Compose, they're listed under **Found on this server** in **Settings > Services**. Choose **Bring in** and innaticalOS takes over running them. They stop and start again, usually within seconds, and their data stays where it is. If one doesn't start, the original comes back.

Containers that were started without Compose can't be brought in, because there's no file that says how to run them.

You can also install anything with a Compose file by choosing **Install service** on the same page. Services you add this way aren't updated from the store.
