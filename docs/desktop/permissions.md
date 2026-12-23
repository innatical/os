# App permissions

This is the design for asking before any app reaches something of yours, including apps that have no sandbox of their own, like AppImages. `crates/innos-confine` does the confining. AppImages opened from Files or the dock run through it, and so do apps started from a `.desktop` file that aren't part of the system.

## What gets confined

What a `.desktop` file runs decides how it starts. The compositor finds the real file behind its command and looks at who can change it.

| The program | What happens |
| --- | --- |
| Only root can change it, and so can the `.desktop` file | It's part of the system, or a Flatpak installed for everyone. It starts as it always has, and Flatpaks have their own sandbox. |
| Someone else can change it | It runs confined. |
| Only root can change it, but someone else can change the `.desktop` file | It isn't listed or started. |

The last row covers launchers in the home folder that run something like `sh`, `env`, `flatpak` or `distrobox`. Confined, they would all be known as the same program and share its permissions, and most of them wouldn't work.

A launcher in the home folder can't replace a system one with the same name.

`xdg-desktop-portal` starts apps itself when another app opens a link, and it can't confine them. innaticalOS keeps it from seeing launchers in the home folder, so links only open in installed apps.

## How a program is confined

`innos-confine` starts the program, and everything below is in place before its first instruction runs.

1. The program is copied to where only root can write, and the kernel seals the copy with fs-verity. The copy is hashed while it's made, so what was checked is what runs.
2. An AppArmor policy named `innos.app.<id>` is loaded. Every process the app starts gets the same label, and none can change it.
3. The app gets its own view of the computer. The system is read-only, its home folder is its own, and it can't see other programs, their files or their sockets.
4. System calls that reach around those walls, such as the ones for the shared kernel keyring, are refused.

The app also gets a temporary folder of its own. It's on disk, because AppImages that can't mount themselves unpack there and can take 700 MB. It's deleted when the app ends.

The session bus reads the label from the kernel, so a service can ask it who is calling and never has to believe the caller. The bus also enforces the policy, so an app can only talk to the desktop portal and `com.innatical.os`. Most apps won't start unless they can take their own name on the bus, so an app may take any name that no service here uses. Other programs' messages to that name never reach it.

## Electron and Chromium

These apps put each web page in a sandbox of their own, which needs new user, process and network namespaces. The policy allows those three kinds and refuses the rest. Inside one, an app still can't mount anything, change network rules or reach what it couldn't before, because the label and the system call rules stay with it. Without this, most Electron AppImages quietly turn their own sandbox off.

## Opening and saving files

The desktop's file picker gives an app the one file the person picked, wherever it is, with no permission for the folder. Portals only do that for apps they know are confined, and they recognise Flatpaks. So each app has a `/.flatpak-info` it can't change, and `innos-confine` keeps the matching record in the person's runtime folder while the app runs. An app sees the files picked for it and not the ones picked for others.

Opening a file with a confined app works the same way. The app gets that file until the person signs out, and can save changes to it.

## The network

Each running app has a cgroup it can't leave, and nftables rules that match it. The app reaches the internet and itself. Services on this computer and devices on the local network are refused, over IPv4, IPv6 and multicast. Something on this computer can still connect to the app, so signing in through a browser works.

`This computer` and `Local network` are permissions like the folders are, but nothing asks for them yet. The person can turn them on in Settings. If the rules can't be loaded, the app doesn't start.

## How asking works

Documents, Downloads, Desktop, Pictures, Music and Videos each have an automount point in the app's home. When the app reaches inside one, the kernel stops it there and tells `innos-confine`. If the answer is yes, the real folder is attached and the app carries on. If it's no, the folder isn't there. After a yes the app uses the real folder directly, so there's no cost to reading and writing.

The desktop UI draws the question in a window of its own. It ignores clicks for its first 0.7 seconds, no key answers it, and other windows can't cover it. Closing it refuses without remembering.

Nothing else can answer. The compositor asks innos for a program over the private connection it gets at sign-in. innos starts `innos-confine` as a unit of its own, for the person that connection belongs to, and passes back a socket. The compositor says which file to start, and `innos-confine` opens it with that person's access. Questions and answers use the same socket. When it closes, like at sign-out, the app ends.

Answers are kept by app ID in `/var/lib/innos/permissions`, where apps can't write. If there's nobody to ask, the answer is no for that time.

## Changing an answer

Settings has an App permissions page with every confined app the person has opened. Each permission can be allowed or refused, and folders can also go back to asking. The page uses the same private connection as the questions, so only the desktop can change an answer, and only for the person signed in.

`innos-confine` watches the answers while an app runs, so a change counts at once. A folder that's turned off is detached, and the network rules are replaced. If the app still has something open in that folder, it can use it until it closes. Settings says so and can close the app.

Forgetting an app clears its answers. The app's own files stay.

## Who an app is

An app's ID decides which files and permissions it has. An AppImage can name the GitHub repository or website it comes from. Anyone can write that name, so `innos-confine` asks the place itself whether it published this exact file. [Verified apps](verified-apps.md) explains what developers do.

| Who vouches for it | Its ID |
| --- | --- |
| A GitHub repository, with the hash of a release file | The repository's number, so it survives a rename |
| A website, in `/.well-known/innos-apps.json` | The app ID listed there, which has to start with the domain backwards |
| Nobody | The hash of its contents |

A website can also sign its releases. `innos-confine` remembers the keys that signed an app, and a new version has to be signed by one of them.

The request is made by a program with no privileges, over HTTPS only. The answer is kept in `/var/lib/innos`, where apps can't write. If the place can't be reached and the person already has an app from it, the new version doesn't start, because it would seem to have lost its files.

When a new app's name is like that of an unverified one the person already has, the desktop asks whether it's a new version. A yes moves the old one's files and permissions to it. A no keeps them apart, and closing the question doesn't start the app. A verified app's files are never offered this way.

The questions and Settings say who an app is from. When a place says a file isn't its own, they say that too.

## Terminal

Terminal is one trusted app, and what you type in it runs as Terminal. It reaches your files as it does today, but not the keyring or other apps' private data. `sudo` asks for confirmation in a prompt the desktop draws. None of this is built.

## Testing

`crates/innos-confine/tests/vm/vm.sh` boots Debian's kernel in QEMU and runs 60 attacks with and without confinement, then checks that ordinary programs still work and who vouches for them, against a website and a GitHub that only exist in the VM. `crates/innos-confine/tests/desktop/desktop.sh` runs the real desktop in a VM, opens an AppImage from Files and answers its questions with the mouse. `apps.sh` next to it does the same with draw.io and Chromium, checks that their own sandboxes are on, and saves files from them. It downloads both the first time. `launchers.sh` starts apps from `.desktop` files, `settings.sh` changes what a running app may do, and `versions.sh` opens new versions of an app nobody vouches for. Set `PORT` to run several of these at once.

## What's left

- Something has to ask for `This computer` and `Local network`. Until then, apps that look for printers or other devices find none.
- A device on the local network with a public IPv6 address counts as the internet.
- The desktop only lists apps from Flathub, so a confined app that adds a launcher for itself doesn't show up anywhere. The launcher stays in the app's own home.
- A link can't open in a browser that's an AppImage. The portal would have to ask innos to start it.
- X11 apps need an X server each, because programs that share one can read each other's keys. For now apps get no X11 at all.
- Saving a complete web page from Chromium keeps the page but not its folder of images, because the picker only hands over one file.
- An app that fails right after it starts shows the person nothing.
- The camera and microphone go through PipeWire, which needs its own rules for each app.
- An app can't replace its own file any more, so self-updating apps need a way to hand innos an update.
- The keyring has to check which app is asking.
- Only AppImages can say where they come from. Other programs are known by their contents.
- GitHub answers 60 requests an hour for each internet address, and checking an app takes at least two. People who share an address may have to wait to open a new version.
- Nothing deletes an app's own files or the copy that runs, so old versions take up space.
