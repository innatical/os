# The command line

`inn` does from a terminal what you'd otherwise do here. It's already on your servers, and you can install it on any other computer:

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

The first time, it shows the server's fingerprint. Compare it with `sudo inn os fingerprint` on the server, because that's what tells you it's really yours.

Your sign-ins are encrypted with a key in your computer's keychain. If there's no keychain, `inn` warns you and saves them in `~/.config/innos/servers.json`, in a file only you can read.

## Everyday commands

```sh
inn os status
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

It picks a healthy copy. Use `--on <server>` or `--copy <number>` to choose one yourself, and `--part <name>` for a service made of several containers. `inn` ends with the same exit code as the command, so it works in scripts too.

Only admins and people whose [role](people.md#roles) lets them run commands can do this, because a session can read the service's secrets. The [audit log](people.md#the-audit-log) records who opened one, where and when, but not what they typed.

## Opening a service on your computer

`inn os forward` puts a service's port on your own computer, whichever server the service is on. Use it to look at something that has no domain, or to open a database in the tools you already have:

```sh
inn os forward api 3000
inn os forward api 8080:3000
inn os forward main 5432
```

The second one uses port 8080 on your computer for the service's port 3000. Only programs on your computer can use it, and it stops when you press Ctrl+C. Name more than one port to open them together.

It needs the same permission as `inn os exec`, and the audit log records who used which port. A database still asks for its own user and password.

## In scripts and CI

Make a developer token and give it to the script in place of your own sign-in:

```sh
inn os tokens create ci
```

Set `INNOS_SERVER` to the server's address and `INNOS_TOKEN` to the token. If the server uses its own certificate, set `INNOS_FINGERPRINT` as well, which that command prints along with the token.

A token can deploy, set secrets, read logs and install native apps. Add `--project <name>` to only let it deploy a single [project](projects.md), which is the better choice whenever it's enough.

For anything else, give the token a [role](people.md#roles):

```sh
inn os tokens create dashboard --role viewer
inn os tokens create nightly --role operator --project shop
```

No token can manage people, whatever its role allows. If the server is on innaticalCloud, use its own address or its [tailnet name](tailscale.md) for a token with a role, because the innaticalCloud address only lets tokens deploy.

## Calling the API

To build something of your own, use [the cluster API](api.md), which works with these tokens and stays the same between versions.

A few other things don't have a command yet, and other pages give you an address like `GET /api/metrics/token` for those. They need an admin, so sign in with a server account and send the token along:

```sh
TOKEN=$(curl -s https://<server>/api/login --json '{"username": "ada", "password": "<password>"}' | jq -r .token)
curl -H "Authorization: Bearer $TOKEN" https://<server>/api/metrics/token
```

`--json` needs curl 7.82 or newer. If the server made its own certificate, curl will refuse to connect, and the easiest way around that is to use the server's [tailnet name](tailscale.md).
