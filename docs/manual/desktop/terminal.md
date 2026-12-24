# The terminal

You can use innaticalOS for years without opening the terminal. If you like working in one, a few things are different here.

## Installing command-line tools

The system itself is read-only, which is what makes [updates](updates.md) safe to undo. It also means that `apt` can't install things straight into it.

When you run `apt install`, innaticalOS offers to set up a Debian environment for you, using Distrobox, and installs there instead. Commands and apps from it show up in your terminal and on your home screen like any others, and it can see your home folder. Run `apt` as yourself, without `sudo`.

`brew` works too. The first time you run it, it sets up Homebrew in a folder of its own. It belongs to whoever set it up, so other accounts on the computer can't use it.

## Containers

Podman is already installed, and it runs without root.

## Looking after servers

If you have innaticalOS servers, `inn` can manage them from here:

```sh
inn login
inn cloud
inn os status
```

`inn os help` lists the rest.

## What survives an update

Your home folder does, and so do changes you make in `/etc`. Anything you force into `/usr` doesn't, because each update brings its own copy.
