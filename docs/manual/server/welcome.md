# Getting to know your server

You run this server from the desktop you're looking at now, in a browser. It works like the desktop on any computer, with a home screen, a dock along the bottom and windows you can move around. The difference is that everything in it happens on the server.

Servers start out in graphite so you can tell them apart from a computer running innaticalOS, which starts out blue. You can pick another color in **Settings > Appearance**.

![The server's desktop in a browser, with its apps and services on the home screen](../images/server-home.webp)

## What's here

| App | What it's for |
| --- | --- |
| [Apps](services.md) | Finding and installing services |
| [Files](files.md) | The files and drives on your server |
| Stats | How busy the processor, memory, storage and network are |
| [Secrets](secrets.md) | Passwords for you, and secrets for your services |
| Terminal | A shell on the server |
| [Deploy](deploys.md) | Running your own services from a file or a git repository |
| Settings | Everything else |
| Manual | What you're reading |

Press <kbd>Ctrl</kbd> <kbd>K</kbd>, or <kbd>Command</kbd> <kbd>K</kbd> on a Mac, to search for any of them. The logo in the top left corner opens control center, where the server tells you when something needs attention.

## Three words worth knowing

A **service** is a program that runs on your server and keeps running, like a photo library, a website or a database.

A **cluster** is several servers working as one. You don't need one to start with, and a single server can join or start a cluster whenever you're ready. [Clusters](clusters.md) explains what you get for it.

The **deploy file** describes the services you want, and the cluster keeps things that way. If you only install services from the store, you'll never need it.

## A good first hour

1. [Install a service](services.md) you'll really use.
2. Decide [how you'll reach the server](reaching.md) when you're away from home.
3. [Send backups to a bucket](backups.md), so you still have your data if the server dies.
4. [Set up an alert webhook](alerts.md), so you hear about problems before anyone tells you.

The third one is the easiest to put off and the one you'd regret most.

## Home and Pro

A new server starts in Home, which has everything for one server. Pro adds clusters and Deploy. You can switch in **Settings > Updates** whenever you like, and nothing you've installed is affected. A server that's in a cluster stays on Pro until it leaves.
