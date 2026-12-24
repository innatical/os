# Services in apps

Some apps can't do their job from inside a window. A VPN has to keep running after its window closes, and has to change how the whole computer reaches the internet. An app from the store can have a service for that, which runs once an administrator allows it.

## Which apps can have one

Only an app the store downloads from its developer can have a service, and only if its listing says so. The listing names the program inside the app that is the service, the arguments it starts with and the powers it needs. An AppImage someone opened from Files can't have one, because nobody has looked at what its service does. Flatpaks can't either, because Flatpak has no way to install something that runs as part of the system.

The listing is kept in the app's record in `/var/lib/innos-apps`, which only root can change. Everything that starts the service or asks about it reads the powers from there, so an app can't ask for more than the store listed.

## How it asks

Installing the app doesn't start its service. The first time the app is opened, the desktop asks in the same kind of window it uses for folders:

> **Allow “Acme VPN” to run in the background and control this computer’s network?**
> It can see and change where everyone’s internet traffic goes, even when the app is closed. It’s from acme.com.

A service affects everyone who uses the computer, so only an administrator can say yes, and they enter their password. Someone who isn't one can have an administrator type their name and password. The desktop sends the password straight to innos, over the connection only that person's desktop has. innos checks it, counts it towards the same limit as the lock screen, and starts the service itself. `innos-confine` only waits for the question to end, so nothing in the session can say yes for the person.

If the answer is no, the app still opens, without its service. That person isn't asked again unless a new version needs more, and Settings can turn it on later. Closing the window isn't an answer, so it asks again next time.

An update can't add a power quietly. If a new version's listing asks for more than was allowed, the service stays off until an administrator has answered again.

## What a yes gives it

innos starts the service as a system unit named `innos-service-<app ID>`. The program comes from the same sealed copy the app runs from. innos starts it again if it fails, when the app is updated and when the computer starts.

- It runs as a user that exists only for it, `innos-service-` and a number, and never as root. It can't become anyone else.
- It has its own AppArmor label, and the same limits on system calls as an app.
- It sees the system read-only, its own processes and a folder for its data, `/var/lib/innos-service`. There are no home folders, other apps' sockets, disks or other devices.
- It shares `/run/innos/service` with its app, which is where its socket goes. The app can connect to a socket there but can't add files. Nobody else sees the folder.
- It reaches the internet like a confined app does. The local network and this computer's own services are off limits.

| Power | What it allows |
| --- | --- |
| `background` | Keep running when nobody has the app open. Every service needs it |
| `network` | Make a network interface, and change routes, DNS and firewall rules |

`network` is the `CAP_NET_ADMIN` capability, `/dev/net/tun` and the part of `systemd-resolved` that changes DNS. It doesn't include raw sockets, kernel settings in `/proc/sys` or loading kernel modules.

There is no power for being root or reading files. An app that needs that can't be listed this way, and belongs in the system image if it belongs anywhere.

## What `network` means for other apps

The limits on what each confined app can reach are firewall rules, and a service with `network` can change firewall rules. So each app's rules are owned by an `nft` process that runs as long as the app does. The kernel refuses changes to them from anything else, even from root, and clearing every rule on the computer leaves them in place. If that process ends, the kernel removes the rules, and the app is stopped at once.

That keeps a VPN from removing the limits, but it doesn't make `network` a small thing to allow. Such a service can still send everyone's traffic wherever it likes, look at what isn't encrypted, change the answers to DNS lookups, and add rules of its own that redirect or block traffic. That includes redirecting a confined app's traffic after its own rules have let it through. It is trust in one developer over the whole computer's network, and the question says so.

## Changing your mind

App permissions in Settings shows which apps have a service, what it's allowed and whether it's running. An administrator can turn it off, which stops it at once, and nobody is asked again until it's turned on there. Turning it on takes a password. Removing the app removes the service, its user and its data.

## Real VPNs

Tailscale's own `tailscaled` 1.106.6 was tried as the service of a test app, without signing in to anything. As an ordinary user with only `network` it makes its interface, adds its routing rules, picks nftables and sets DNS through `systemd-resolved`. It hasn't been tried with a tailnet. This is what was learned:

- It needs a user with a real account, because the system bus hangs up on users without one.
- It only takes changes from root or from the person set with `tailscale set --operator`. An app that isn't run by that person can only look.
- Sharing the computer as an exit node or a route to other networks needs IP forwarding, which `network` doesn't allow.
- It can't reach devices on the local network directly, so traffic between two computers at home takes a longer way.
- Confined apps can't reach other devices on a tailnet, whose addresses count as the local network, until they're allowed that.

Mullvad hasn't been tried. A service can come from a `.deb` too, but neither app is listed yet. Mullvad has to be tried first, and Tailscale would need a window of its own, since it has none for Linux.

## Testing

`crates/innos-confine/tests/desktop/services.sh` runs the real desktop in a VM with an app and a service made for the test. It answers the questions with the wrong password, as someone who isn't an administrator, with a no and with a yes. The service then tries to get out, with and without `network`. The test also updates the app to need more, restarts the computer, turns the service off and removes the app.

## What's left

- Someone who uses a program that looks like the desktop's question could type their password into it. Nothing tells the two apart yet.
- A service that fails five times within a minute stays off until it's turned on again or the computer restarts. Settings says that it keeps stopping, but not why.
- A service can't tell which person is using its app, apart from the user ID on the other end of its socket.
