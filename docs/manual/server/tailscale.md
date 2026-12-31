# Tailscale

Tailscale puts your devices on a private network called a tailnet. Add your server, and you can open it from any of them, wherever you are. You don't need innaticalCloud for this.

1. Open **Settings > Tailscale** and sign in, or paste an auth key.
2. Turn on HTTPS certificates in your tailnet's DNS settings.

The control panel then opens at the server's tailnet name, like `tower.your-tailnet.ts.net`. You sign in as usual.

![Tailscale in Settings, with a button to add each service to your tailnet](../images/server-tailscale.webp)

## Adding services

On the same page, choose **Add to tailnet** next to a service and approve it. It gets a name made from the cluster and the service, like `homelab-wiki.your-tailnet.ts.net`. Without a cluster, the server's name comes first.

- **Everyone on your tailnet can open it without signing in**, so think about who that is.
- Each service counts as a device on your Tailscale plan.
- Tailscale signs devices out after 180 days. Turn off key expiry in its admin console, or approve the service again when it asks.

## Databases

Postgres and MySQL databases can join too, so you can use them from your own computer. Give the database a login in the [deploy file](databases.md#giving-out-less-access):

```toml
[databases.main]
engine = "postgres"
logins = { analyst = { name = "shop", access = "read", hide = ["sessions"], statement_timeout = "1m" } }
```

It answers on its usual port, like `homelab-main.your-tailnet.ts.net:5432`, and always at the copy that takes writes.

An admin can get the password and a ready-made URL from `GET /api/deploy/databases/{name}/logins/{login}` ([how to call it](command-line.md#calling-the-api)). For Postgres, that also returns the certificate authority for `sslmode=verify-ca`.

## In a cluster

- Services you add belong to the whole cluster. If a server goes offline, another takes over without a new approval.
- Under **Control panel**, add one name for the whole cluster, like `homelab.your-tailnet.ts.net`. It always reaches a server that's running, so use it for bookmarks, the command line and deploys. It can be away for up to a minute when another server takes over.
- Each server signs in to Tailscale separately, so do that on every one you want to open directly.
- The control panel can't open at the tailnet name of an [entry](domains.md), because your public sites already use port 443 there. Services aren't affected.
