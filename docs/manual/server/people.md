# People

Open **Settings > People** to let someone else use the server.

![People in Settings, with an owner, an admin and a standard user](../images/server-people.webp)

- **With the server's own accounts,** choose **Add person** and give them a username and a password of at least 12 characters.
- **With innaticalCloud,** choose **Invite person** and enter their email. They sign in with their innaticalID.

## Account types

| Type | What they can do |
| --- | --- |
| **Standard** | Use a desktop, their own files and the services you share with them. They can't install or change anything |
| **Limited** | Only what their roles allow. They have no desktop, files or terminal |
| **Admin** | Everything, including any command as root. Treat it like the root password |

## Roles

Roles let someone who isn't an admin work on the whole cluster or on one [project](projects.md). Choose **Roles** in the **⋯** menu next to their name. Someone can have several. Click a role to see everything it allows.

| Role | What it allows |
| --- | --- |
| **viewer** | Seeing everything and reading logs |
| **developer** | Also deploying, restarting services and setting secrets, but not reading them back |
| **operator** | Running the cluster day to day, with databases, backups, commands in services, traffic and updates |

With a role in one project, someone only sees that project. Traffic, servers, people and the audit log always need a role for the whole cluster.

To make your own, choose **New role** and tick what it allows. Changes reach everyone who has the role right away.

```sh
inn os people add grace --role developer --project shop
inn os people role grace viewer
inn os roles save release-manager --allow logs,deploy,operate
```

**Be careful with deploying.**

- Someone who can deploy to the whole cluster can run any container, which is close to being an admin.
- Someone who can deploy a project can also get at its secrets, by deploying code that prints them.

Someone who can manage people can only give out roles they have themselves, and can't change admins.

## Organizations

If the server belongs to an innaticalCloud organization, you can give roles to a whole team. Choose **Roles** next to one of the organization's roles in **Settings > People**.

```sh
inn os roles organization
inn os roles give Backend developer --project shop
```

The organization decides who can open the server:

- **Use servers** gives someone a standard account the first time they sign in. You can change it to limited.
- **Administer servers** makes them an admin here.

New roles count from the next sign-in. The server checks every 15 minutes for roles that were taken away, and signs out anyone who can't open it anymore. On a server with its own accounts, their account stays until you remove it.

Anyone who can give out a role on innaticalCloud also gives out what you've connected to it here.

## The audit log

**Settings > Audit log** and `inn os audit` show who changed what, when and from where. They include sign-ins, refused attempts and every time someone read a password.

Entries are kept for 90 days. The log can't stop an admin who wants to hide something, because they can run commands as root.

## Your own account

**Settings > Account** is where you look after your own account.

- **Your innaticalID:** link it to sign in without a password. The server has to be connected to innaticalCloud, and you have to open it at its [Tailscale](tailscale.md) name.
- **Your password:** changing it signs out every other device. Your account on the server gets the new password too, unless you had given it a different one.
- **Your devices:** see where you're signed in and sign out any you don't use anymore. In a cluster, each server has its own list.

## Removing someone

They lose access right away. Their account and files stay on the server.
