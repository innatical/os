# System updates

The Linux underneath innaticalOS needs updates too, and a server nobody has touched for a year is how most of them get broken into. innaticalOS installs them for you, using whichever package manager the server has. It works with apt, dnf, zypper and pacman.

Security fixes install every day, and everything else once a week on Tuesday, in the three hours from 4am UTC. The server restarts afterwards if an update needs it. **Settings > Updates** changes the days, the time and whether any of this is automatic.

## Why updates wait

A new version waits two days before it installs. If it turns out to be broken or tampered with, it has usually been pulled by then. Arch Linux and openSUSE Tumbleweed wait a week, because they take new releases quickly and have to update everything together.

**Update now** skips the wait.

## Unsafe versions

We publish a signed list of package versions that are known to be unsafe, like a release with a backdoor in it. Servers check it every hour and never install anything on it.

If a server already has one of those versions, Settings warns you. The fix installs as soon as your distribution has one, without waiting for the usual day.

## In a cluster

Servers update one at a time. Before one starts, its services move to the others and its databases hand over to a standby, so anything with more than one copy keeps running. The cluster waits until everything is settled before it moves on to the next. If a server fails to update or doesn't come back, the rest stop and wait for you.

A server on its own is away for a few minutes while it restarts.

## Systems that look after themselves

Fedora CoreOS, openSUSE MicroOS and others with a read-only system have their own way of updating, so innaticalOS leaves them alone.
