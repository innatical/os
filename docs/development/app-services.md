# Services in apps

Some apps can't do their job from inside a window. A VPN has to keep running after its window closes, and has to change how the whole computer reaches the internet. An app from the store can have a service for that, which runs once an administrator allows it.

## Which apps can have one

| App | Can have a service |
| --- | --- |
| Downloaded by the store from its developer | Yes, if its listing says so |
| An AppImage opened from Files | No, because nobody has looked at what its service does |
| A Flatpak | No, because Flatpak can't install something that runs as part of the system |

The listing names the program that is the service, its arguments and the powers it needs. It's kept in the app's record in `/var/lib/innos-apps`, which only root can change. Everything reads the powers from there, so an app can't ask for more than the store listed.

## How it asks

Installing the app doesn't start its service. The desktop asks the first time the app is opened:

> **Allow “Acme VPN” to run in the background and control this computer’s network?**
> It can see and change where everyone’s internet traffic goes, even when the app is closed. It’s from acme.com.

A service affects everyone, so only an administrator can say yes, with their password. Anyone else can have an administrator type their name and password.

- **Yes** starts the service.
- **No** opens the app without it. That person isn't asked again unless a new version needs more, and Settings can turn it on later.
- **Closing the window** isn't an answer, so it asks again next time.

**Nothing in the session can say yes for the person.** The question is the desktop's own password prompt, whether it's asked when the app opens or from Settings. The compositor sends the password straight to innos, over the connection only that person's desktop has. innos checks it, counts it towards the same limit as the lock screen, and starts the service itself. `innos-confine` only waits for the question to end.

**An update can't add a power quietly.** If a new version asks for more than was allowed, the service stays off until an administrator has answered again.

## What a yes gives it

innos starts the service as a system unit named `innos-service-<app ID>`, from the same sealed copy the app runs from. It starts again if it fails, when the app is updated and when the computer starts.

- **User:** it runs as `innos-service-` and a number, a user that exists only for it. It's never root and can't become anyone else.
- **Limits:** it has its own AppArmor label, and the same limits on system calls as an app.
- **Files:** it sees the system read-only, its own processes, and a folder for its data in `/var/lib/innos-service`. It can't see home folders, other apps' sockets, disks or other devices.
- **Its app:** they share `/run/innos/service`, where its socket goes. The app can connect there but can't add files, and nobody else sees the folder.
- **Network:** it reaches the internet, but not the local network or this computer's own services.

| Power | What it allows |
| --- | --- |
| `background` | Keep running when nobody has the app open. Every service needs it |
| `network` | Make a network interface, and change routes, DNS and firewall rules |

`network` is the `CAP_NET_ADMIN` capability, `/dev/net/tun` and the part of `systemd-resolved` that changes DNS. It doesn't include raw sockets, kernel settings in `/proc/sys` or loading kernel modules.

There is no power for being root or reading files. An app that needs that can't be listed this way.

## What `network` means for other apps

**It can't remove the limits on confined apps.** Each app's firewall rules are owned by an `nft` process that runs as long as the app does. The kernel refuses changes to them from anything else, even root, and clearing every rule on the computer leaves them in place. If that process ends, the app is stopped at once.

**It can still do a lot.** A service with `network` can:

- send everyone's traffic wherever it likes, and read what isn't encrypted,
- change the answers to DNS lookups,
- redirect or block traffic, including a confined app's after its own rules have let it through.

Allowing it means trusting one developer with the whole computer's network, and the question says so.

## Changing your mind

App permissions in Settings shows which apps have a service, what it's allowed and whether it's running.

- An administrator can turn it off, which stops it at once. Nobody is asked again until it's turned on there.
- Turning it on opens the same question, which takes a password.
- Removing the app removes the service, its user and its data.

## Real VPNs

Tailscale's own `tailscaled` 1.106.6 was tried as the service of a test app, without signing in or a tailnet. As an ordinary user with only `network`, it makes its interface, adds its routing rules, picks nftables and sets DNS through `systemd-resolved`. We learned that:

- It needs a user with a real account, because the system bus hangs up on users without one.
- It only takes changes from root or the person set with `tailscale set --operator`. Anyone else's app can only look.
- Sharing the computer as an exit node or a route needs IP forwarding, which `network` doesn't allow.
- It can't reach devices on the local network directly, so traffic between two computers at home takes a longer way.
- Confined apps can't reach other devices on a tailnet until they're allowed the local network, because those addresses count as part of it.

Neither Tailscale nor Mullvad is listed yet. Mullvad has to be tried first, and Tailscale would need a window of its own, since it has none for Linux. A service can come from a `.deb` too.

## Testing

`crates/innos-confine/tests/desktop/services.sh` runs the real desktop in a VM with a test app and service.

- It answers the questions with the wrong password, as someone who isn't an administrator, with a no and with a yes.
- The service tries to get out, with and without `network`.
- It updates the app to need more, restarts the computer, turns the service off and removes the app.

## What's left

- Nothing tells the desktop's question apart from a program that imitates it, so someone could type their password into the wrong one.
- A service that fails five times within a minute stays off until it's turned on again or the computer restarts. Settings says that it keeps stopping, but not why.
- A service can't tell which person is using its app, apart from the user ID on the other end of its socket.
