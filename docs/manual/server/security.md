# Security

## Who to trust with what

- **Admins** can do anything root can, because they can run any container.
- **Everyone else** should have a standard account. They get their own files and passwords, and the services you share.
- **People who work on what you deploy** can have a [role](people.md#roles) for just the projects they need.

## Before it's set up

A new server belongs to whoever enters its setup code first. Only root can read that code, so finding the page isn't enough to claim it.

The setup page uses plain HTTP, because there's no certificate yet. It only answers on private addresses and never asks for a password.

On a server you run on your own, compare the certificate with `sudo inn os fingerprint` the first time you connect. That's the only way to know nobody is in between.

## What innaticalCloud can see

**It can't read your traffic.** Browsers set up encryption with your server through our relay, and the server's key never leaves the server.

**You do have to trust the page we serve.** The page at your innaticalCloud address loads its code from us, and that code could do anything you can do there. To avoid that, use the server's own address or Tailscale.

- Linking needs approval both in innaticalCloud and on the server.
- Your server's internet address isn't published. Someone you've given access can see it once they sign in, because their browser [connects straight to your server](reaching.md#direct-connections). Turn that off with `direct_connections` in [the config file](config.md).
- Services are private until you share them, and closed to your own network until you open them.
- The control panel asks for a recent sign-in, even if your browser remembers you.

## Tailscale

innaticalCloud never learns the server's [tailnet](tailscale.md) address.

Anyone on your tailnet can open the services you've added to it without signing in, so only share it with people you'd let use them. The control panel still asks for a sign-in, which goes through innaticalCloud on a linked server.

## What services can reach

Containers can't connect to SSH, the setup page, the port that servers talk to each other on, or a tunnel's metrics. That goes for the server they run on and every other server in the cluster. [Services can still reach each other](deploy-file.md#reaching-it).

This doesn't apply to a container that uses the server's own network. If a tool in a container has to manage your servers over SSH, turn on `server_ports_for_services` in [the config file](config.md) on the server it runs on.

## On a cloud server

Services can't reach the cloud's metadata address, because the script that set the server up can be read there, along with any secrets in it. If a service signs in with the machine's cloud role, turn on `metadata_for_services` in [the config file](config.md).

## Reporting a problem

Please [report security problems privately on GitHub](https://github.com/innatical/os/security/advisories/new), not in a public issue.
