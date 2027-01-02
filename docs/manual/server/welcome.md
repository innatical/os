# Getting to know your server

You run this server from a desktop in your browser. It works like the desktop on any computer, but everything in it happens on the server.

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

- Press <kbd>Ctrl</kbd> <kbd>K</kbd>, or <kbd>Command</kbd> <kbd>K</kbd> on a Mac, to search your apps, your notes, the files in your home folder, Settings and this manual.
- Drag an app or a file into the dock along the bottom to keep it there. To take it out, right-click it and choose **Unpin from dock**.
- Click the logo in the top left corner to open control center, which shows when something needs attention.
- Pick another color in **Settings > Appearance**. Servers start in graphite and desktops in blue, so you can tell them apart.

## Three words worth knowing

- A **service** is a program that keeps running on your server, like a photo library, a website or a database.
- A **cluster** is several servers working as one. You can start with one server and [make a cluster](clusters.md) later.
- The **deploy file** describes the services you want, and the cluster keeps them running. You don't need it for services from the store.

## A good first hour

1. [Install a service](services.md) you'll really use.
2. Decide [how you'll reach the server](reaching.md) when you're away from home.
3. [Send backups to a bucket](backups.md), so you still have your data if the server dies.
4. [Set up an alert webhook](alerts.md), so you hear about problems early.

Don't skip the third one.

## Home and Pro

Home has everything for one server, and it's what a new server starts in. Pro adds clusters and Deploy.

Switch in **Settings > Updates** whenever you like. Your services aren't affected. A server in a cluster stays on Pro until it leaves.
