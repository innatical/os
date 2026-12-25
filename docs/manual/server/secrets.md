# Secrets and passwords

The Secrets app has two kinds of vault, and it matters which one you put something in.

**Locked vaults** are for people. They're encrypted on your device before they're saved, so the server only holds a sealed copy it can't read. Your personal vault is one, and so are any you share with others. They hold logins, one-time codes, cards, notes, SSH keys and identities.

**Deploy vaults** are for services. The server can open these by itself, so a service can start after a power cut without waiting for anyone to sign in. That also means an admin on the server can read them.

![The Shared vault in the Secrets app, with a list of secrets for services](../images/server-shared.webp)

As a rule, if a person types it, lock it. If a program needs it, use a deploy vault.

## Opening locked vaults

You set up a **keyring** the first time. On a server linked to innaticalCloud, you unlock it by approving a request with your innaticalID, and you can add a password as well. Otherwise you choose a password.

Nobody can reset that password, including us. If you forget it and have no other way in, you have to start over with an empty keyring.

The keyring locks itself after 15 minutes without use.

## Sharing

Make a vault, choose **Locked**, and pick who can open it. When you remove someone they lose access right away, and the vault gets a new key. They could have copied something while they had it, so change any password that matters.

## Secrets for services

A service in the [deploy file](deploy-file.md) lists the secrets it needs by name and gets each one as an environment variable. It looks in these places, in order:

1. its own vault,
2. its [project's](projects.md) vault,
3. the shared vault.

![A service looks in its own vault first, then in its project's, then in the shared one](../images/secrets.webp)

Put a secret in the narrowest one that works. If two services need the same key, the project's vault saves you from changing it twice.

You can set them on the Secrets page in Deploy, or from your computer:

![Secrets in Deploy, grouped by the service they belong to](../images/server-deploy-secrets.webp)

```sh
inn os secrets set API_KEY --service api
```

A service that's missing a secret waits, and Deploy shows you which one it's waiting for.

To take a secret from a vault you made in the Secrets app, put the vault's name in front of it, like `billing/STRIPE_KEY`. The service gets it as `STRIPE_KEY`. Only admins can make deploy vaults, and a service can never read a locked one, so a vault you share with a few people can't end up in a service by accident.

### As a file

Some programs want a file and not a variable, such as a certificate's key. Say where the service should find it:

```toml
[services.proxy]
image = "ghcr.io/acme/proxy:2"
port = 8443
secrets = ["API_KEY", { name = "TLS_KEY", file = "/run/secrets/tls.key" }]
reload = "HUP"
```

The file is only ever kept in the server's memory, and the service can read it but not change it.

When a secret changes, the service's copies are replaced, just like with variables. If your program can read its files again while it runs, set `reload` to the signal that tells it to, `"HUP"`, `"USR1"`, `"USR2"` or `"WINCH"`. The file then changes in place within a few seconds, and the program gets the signal.

After a server restarts, services with secrets in files start as soon as it can open its vault.

If the secret is a key for AWS, Google Cloud or Azure, you may not need one at all. A service can [prove who it is](cloud-access.md) to them instead.

## If the server can't open its vault

The key is locked to the server's security chip when it has one, and a firmware update can break that. In a cluster, another server passes the key along by itself. On its own, a server linked to innaticalCloud can get it back when you approve it with your innaticalID.
