# People

Open **Settings > People** to let someone else use the server.

![People in Settings, with two admins and one standard user](../images/server-people.webp)

On a server with its own accounts, choose **Add person** and give them a username and a password of at least 12 characters. On a server that uses innaticalCloud, choose **Invite person** and enter their email. They sign in with their innaticalID, or make one with that email.

Each person gets their own desktop, their own files and an account on the server underneath.

## Admins

New people are standard users. They can open services and look after their own files, but they can't install, change or remove anything.

An admin can run any container and any command as root, so making someone an admin is the same as giving them the root password. There's no smaller version of it. To let someone deploy or read logs without that, give them a [developer token](command-line.md) instead.

## Removing someone

They lose access right away. Their account and files stay on the server in case you need something from them.
