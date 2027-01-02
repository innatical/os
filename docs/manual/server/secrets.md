# Secrets and passwords

The Secrets app has two kinds of vault. If a person types it, use a locked vault, under **Vaults** in the sidebar. If a program needs it, use a deploy vault, under **For services**.

| | Locked vaults | Deploy vaults |
| --- | --- | --- |
| For | People | Services |
| Hold | Logins, one-time codes, cards, notes, SSH keys and identities | Secrets that services start with |
| The server can read them | No, they're encrypted on your device | Yes, so services can start without you |
| Admins can read them | Only if you share them | Yes |

![The Shared vault in the Secrets app, with a list of secrets for services](../images/server-shared.webp)

## Opening locked vaults

You set up a **keyring** the first time, and it opens your locked vaults.

- On a server linked to innaticalCloud, you unlock it with your innaticalID. You can add a password too.
- On any other server, you choose a password.

**Nobody can reset that password, including us.** If you forget it and have no other way in, you start over with an empty keyring.

The keyring locks after 15 minutes without use.

## Sharing

Make a vault with the + next to **Vaults**, then choose **Manage** to pick who can open it.

If you remove someone, they lose access right away. They may have copied something before that, so change any password that matters.

## Secrets for services

A service in the [deploy file](deploy-file.md) lists the secrets it needs by name, and gets each one as an environment variable. It uses the first one it finds in these places:

1. its own vault,
2. its [project's](projects.md) vault,
3. the shared vault.

![A service looks in its own vault first, then in its project's, then in the shared one](../images/secrets.webp)

To set them, open **Deploy**, then **Secrets**, and choose a project or **Shared**. You can also open a project and press **Secrets**, or set them from your computer. A service with a missing secret waits, and Deploy shows which one.

![Secrets in Deploy](../images/server-deploy-secrets.webp)

```sh
inn os secrets set API_KEY --service api
```

To use a deploy vault you made in the Secrets app, write its name first, like `billing/STRIPE_KEY`. The service gets it as `STRIPE_KEY`. Each secret shows which services use it, and the ones a service still needs are at the top of the list. Only admins can make deploy vaults, and services can never read locked ones.

### As a file

Some programs want a file and not a variable. Say where it should go:

```toml
[services.proxy]
image = "ghcr.io/acme/proxy:2"
port = 8443
secrets = ["API_KEY", { name = "TLS_KEY", file = "/run/secrets/tls.key" }]
reload = "HUP"
```

The file is read-only and only kept in memory.

When a secret changes, the service's copies are replaced. To avoid that for files, set `reload` to a signal that makes your program read them again. It can be `"HUP"`, `"USR1"`, `"USR2"` or `"WINCH"`.

For AWS, Google Cloud or Azure, a service can [prove who it is](cloud-access.md) and needs no key at all.

## If the server can't open its vault

This can happen after a firmware update, because the key is locked to the server's security chip.

- In a cluster, another server passes the key along by itself.
- On its own, a server linked to innaticalCloud gets it back when you approve it with your innaticalID.
