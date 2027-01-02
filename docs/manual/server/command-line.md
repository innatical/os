# The command line

`inn` does from a terminal what you'd otherwise do here. It's already on your servers. To install it on another computer:

```sh
curl -fsSL https://innatical.cloud/install | sh -s -- --client
```

## Signing in

If your servers are on innaticalCloud:

```sh
inn login
inn cloud             # list your servers
inn cloud use home    # pick the one commands are for
```

For any other server, use its address, with your username and password there:

```sh
inn os connect 192.168.1.20
```

The first time, it shows the server's fingerprint. Compare it with `sudo inn os fingerprint` on the server, to be sure it's really yours.

Your sign-ins are encrypted with a key in your computer's keychain. Without a keychain, `inn` warns you and saves them in `~/.config/innos/servers.json`, which only you can read.

## Everyday commands

```sh
inn os status
inn os spikes
inn os services restart web
inn os logs web -f
inn os deploy apply deploy.toml
inn os secrets set API_KEY
inn os db query main "select count(*) from users"
inn os backups run web
inn os cluster
```

`inn os help` lists the rest, and `--help` after any command explains it. Three options work almost everywhere:

- `--server <name>` uses another server, just this once.
- `--json` prints something a script can read.
- `--yes` skips the questions, on commands that ask one.

## Running a command in a service

`inn os exec` opens a shell inside a running service, whichever server it's on. Put a command after `--` to run just that:

```sh
inn os exec api
inn os exec api -- bin/console
inn os exec api -- cat /var/lib/acme/export.csv > export.csv
```

It picks a healthy copy unless you choose one:

- `--on <server>` or `--copy <number>` picks the copy.
- `--part <name>` picks a container, for a service made of several.

You have to be an admin or have a [role](people.md#roles) that lets you run commands, because a session can read the service's secrets. The [audit log](people.md#the-audit-log) records who opened one, but not what they typed.

In scripts, `inn` ends with the same exit code as the command.

## Opening a service on your computer

`inn os forward` puts a service's port on your own computer. Use it for something that has no domain, or to open a database in your own tools:

```sh
inn os forward api 3000
inn os forward api 8080:3000
inn os forward main 5432
```

`8080:3000` uses port 8080 on your computer for the service's port 3000. You can name more than one port. It stops when you press Ctrl+C.

Only programs on your computer can use the port, and a database still asks for its own user and password. You need the same permission as for `inn os exec`.

## In scripts and CI

Give a script a developer token, not your own sign-in:

```sh
inn os tokens create ci
```

Then set these for the script:

| Variable | What it holds |
| --- | --- |
| `INNOS_SERVER` | The server's address |
| `INNOS_TOKEN` | The token |
| `INNOS_FINGERPRINT` | The fingerprint printed with the token, if the server uses its own certificate |

A token can deploy, set secrets, read logs and install native apps. **Add `--project <name>` when it only needs one [project](projects.md).**

For anything else, give the token a [role](people.md#roles):

```sh
inn os tokens create dashboard --role viewer
inn os tokens create nightly --role operator --project shop
```

- No token can manage people, whatever its role allows.
- A token with a role doesn't work at the innaticalCloud address, which only lets tokens deploy. Use the server's own address or its [tailnet name](tailscale.md).

## Calling the API

To build something of your own, use [the cluster API](api.md). It works with these tokens and stays the same between versions.

A few things have no command yet, and other pages give you an address like `GET /api/metrics/token` for those. They need an admin, so sign in with a server account and send the token along:

```sh
TOKEN=$(curl -s https://<server>/api/login --json '{"username": "ada", "password": "<password>"}' | jq -r .token)
curl -H "Authorization: Bearer $TOKEN" https://<server>/api/metrics/token
```

- `--json` needs curl 7.82 or newer.
- If the server made its own certificate, curl refuses to connect. The easiest fix is to use the server's [tailnet name](tailscale.md).
