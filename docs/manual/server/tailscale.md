# Tailscale

Tailscale puts your devices on a private network of their own, called a tailnet. Add your server to it and you can open the server from any of them, wherever you are. Nothing goes through innaticalCloud, and you don't need to be linked to it.

Open **Settings > Tailscale** and sign in, or paste an auth key. There's nothing to install on the server.

![Tailscale in Settings, with a button to add each service to your tailnet](../images/server-tailscale.webp)

Next, turn on HTTPS certificates in the DNS settings of your tailnet. The control panel then opens at the server's tailnet name, like `tower.your-tailnet.ts.net`, and you sign in the way you do at home.

## Adding services

Under Services on the same page, choose **Add to tailnet** next to a service and approve it in the window that opens. It joins as a device of its own, named after the cluster and the service, like `homelab-wiki.your-tailnet.ts.net`. A server that isn't in a cluster uses its own name instead.

Services open at these names without a sign-in, because only your tailnet can reach them. Think about who else is on your tailnet before you add one.

Each service counts as a device on your Tailscale plan. Tailscale also signs devices out after 180 days unless you turn off key expiry for them in its admin console. When that happens, the service shows its approval link again.

## Databases

Postgres and MySQL databases can join too, so you can connect from your own computer or a reporting tool. Give the database a login for it in the [deploy file](databases.md):

```toml
[databases.main]
engine = "postgres"
logins = { analyst = { name = "shop", access = "read", hide = ["sessions"], statement_timeout = "1m" } }
```

The database then answers on its usual port, like `homelab-main.your-tailnet.ts.net:5432`, and always at whichever copy takes writes. `GET /api/deploy/databases/{name}/logins/{login}` gives an admin the password, the address and a ready-made URL ([how to call it](command-line.md#calling-the-api)). For Postgres it also returns the certificate authority to use with `sslmode=verify-ca`.

## In a cluster

The services you've added belong to the whole cluster. If the server running their tailnet devices goes offline, another one takes over, and you don't have to approve them again.

Each server's own connection is separate, so sign in on each one you want to open directly.

The control panel needs port 443 on the server's tailnet address. An entry already uses that port for your public sites, so the panel can't open there on that server. Services aren't affected.
