# Security

This page explains what your server protects, what it doesn't, and what innaticalCloud can see.

## Who to trust with what

Treat an admin account like root on the server. Admins can run any container, and a container can be given the whole machine.

Give everyone else a standard account. They can use the services you share with them, their own files and their own passwords. If someone works on what you deploy, give them a [role](people.md#roles) for just the projects they need.

## Before it's set up

A new server belongs to whoever enters its setup code first. Only root can read the code, so someone who merely finds the page can't claim the server.

Until then, the setup page is plain HTTP, because the server doesn't have a certificate yet. It only answers on private addresses and never asks for a password over that connection.

A server you run on your own then makes its own certificate. Compare its fingerprint with `sudo inn os fingerprint` the first time you connect, because that's the only way to know nobody is in between.

## What innaticalCloud can see

Linking needs approval both in innaticalCloud and on the server, and the key that proves the link stays on the server.

Remote access is a single outgoing connection to our relay. Browsers set up encryption with your server through it, and the server's TLS key never leaves the server, so the relay only passes along traffic it can't read.

There's one thing you do have to trust us with. The page at your innaticalCloud address loads its code from innaticalCloud, and code we served could do anything you can do on that page. If that's not acceptable to you, use the server's own address or Tailscale.

Services are private until you share them, and their ports are closed to your own network until you open them. The control panel asks for a recent sign-in even if your browser remembers you.

`local.<your address>` puts your server's home network address in public DNS. It's off until you turn it on.

## Tailscale

[Tailscale](tailscale.md) doesn't involve innaticalCloud, which never learns the server's tailnet address.

Anyone on your tailnet can open the services you've added to it without signing in, so only share your tailnet with people you'd let use them. The control panel still asks for a sign-in. On a linked server that goes through innaticalCloud, which only sends you back to a tailnet name the server has signed.

## Reporting a problem

Please don't open a public issue for a security problem. [Report it privately on GitHub](https://github.com/innatical/os/security/advisories/new) instead.
