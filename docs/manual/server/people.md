# People

Open **Settings > People** to let someone else use the server.

![People in Settings, with an owner, an admin and a standard user](../images/server-people.webp)

On a server with its own accounts, choose **Add person** and give them a username and a password of at least 12 characters. On a server that uses innaticalCloud, choose **Invite person** and enter their email. They sign in with their innaticalID, or make one with that email.

## Account types

- **Standard** is for someone who uses the server. They get a desktop, files and an account on the server underneath, and can open the services you share with them. They can't install, change or remove anything.
- **Limited** is for someone who only works on what you deploy. They have no desktop, files or terminal, and see nothing until you give them a role.
- **Admin** can do everything. An admin can run any container and any command as root, so it's the same as giving someone the root password.

## Roles

Roles let someone who isn't an admin work on the cluster. Choose **Roles** next to their name, then pick a role and whether it counts for the whole cluster or for one [project](projects.md). Someone can have several.

- **viewer** sees everything and reads logs.
- **developer** can also deploy, restart services and set secrets, but not read the secrets back.
- **operator** runs the cluster day to day. That includes databases, backups, commands in services, traffic and updates.

Someone with a role in one project only sees that project's services, deploys, secrets and backups. Managing traffic, servers, people and the audit log always counts for the whole cluster.

To make your own role, choose **New role** and tick what it allows. Changing a role changes it right away for everyone who has it.

```sh
inn os people add grace --role developer --project shop
inn os people role grace viewer
inn os roles save release-manager --allow logs,deploy,operate
```

Two roles give more than their names suggest:

- Someone who can deploy to the whole cluster can deploy any container there, so only give that to people you'd nearly trust as an admin.
- Someone who can deploy a project can deploy code that prints the project's secrets, even if they can't read them any other way.

Someone who can manage people can only give out roles they have themselves, and can't change admins.

## Organizations

If the server belongs to an innaticalCloud organization, you can give roles to a whole team at once. **Settings > People** lists the organization's roles. Choose **Roles** next to one, and everyone who has it on innaticalCloud gets what you pick, on top of any roles of their own.

```sh
inn os roles organization
inn os roles give Backend developer --project shop
```

The organization decides who can open the server, with its **Use servers** and **Administer servers** permissions. Someone who can administer servers is an admin here, so roles don't change anything for them. Everyone else gets a standard account the first time they sign in, which you can change to limited.

When someone gets a role on innaticalCloud, they have it here the next time they sign in. The server also checks every 15 minutes. If someone lost a role or left the organization by then, the server takes back what it gave them, and signs them out if they can't open the server anymore. On a server with its own accounts, their account stays until you remove it.

Anyone who can give out a role on innaticalCloud can give people what it allows here, so keep that in mind before you connect it to a powerful role.

## The audit log

**Settings > Audit log** shows who changed something, what it was, when, and where they connected from. It also lists sign-ins, refused attempts, and every time someone read a password. Developer tokens are listed by name.

Each server keeps its own entries for 90 days, and the page puts them together. `inn os audit` prints the same list. An admin can run commands as root, so the log won't stop one who wants to hide something.

## Removing someone

They lose access right away. Their account and files stay on the server in case you need something from them.
