# System updates

innaticalOS also updates the Linux underneath it, using apt, dnf, zypper or pacman.

| | By default |
| --- | --- |
| Security fixes | Every day |
| Everything else | On Tuesdays |
| Time | Between 4am and 7am UTC |
| Restart | Only if an update needs it |

You can change all of this in **Settings > Updates**.

## Why updates wait

A new version waits two days before it installs, because broken or tampered ones have usually been pulled by then. On Arch Linux and openSUSE Tumbleweed it waits a week.

**Update now** skips the wait.

## Unsafe versions

We publish a signed list of package versions that are known to be unsafe, like a release with a backdoor. Servers check it every hour and never install anything on it.

If a server already has one, Settings warns you, and the fix installs as soon as your distribution has it.

## In a cluster

Servers update one at a time. Services move to the others first and databases hand over to a standby, so anything with more than one copy keeps running. If a server fails to update or come back, the rest stop and wait for you.

A server on its own is away for a few minutes while it restarts.

## Updating innaticalOS

In a cluster, **Settings > Updates** lists every server with its version and how it's doing. **Update all servers** goes through them one at a time, starting with the witness, and waits for each one to come back before the next. If one can't update, the rest stay as they are until you choose **Carry on**.

Services keep running while innaticalOS updates, and connections between them stay open. They pause for a second or two.

`inn os updates install` does the same from the command line. Add `--on` to update a single server.

## Systems that look after themselves

Fedora CoreOS, openSUSE MicroOS and other read-only systems update themselves, so innaticalOS leaves them alone.
