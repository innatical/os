# The terminal

You never need the terminal, but if you like using one, a few things are different here.

## Installing command-line tools

The system is read-only, so tools install into places of their own.

- **`apt install`** offers to set up a Debian environment with Distrobox. Its commands and apps show up like any others, and it can see your home folder. Run it without `sudo`.
- **`brew`** sets up Homebrew the first time you run it. Only the account that set it up can use it.

## Containers

Podman is already installed, and it runs without root.

## Looking after servers

`inn` manages your innaticalOS servers from here:

```sh
inn login
inn cloud
inn os status
```

`inn os help` lists the rest.

## What survives an update

Your home folder and changes in `/etc` stay. Changes in `/usr` don't.
