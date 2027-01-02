# App permissions

Apps have to ask before they reach something of yours, even apps with no sandbox of their own, like AppImages. `crates/innos-confine` does the confining.

## What gets confined

AppImages opened from Files or the dock always run confined. For a `.desktop` file, the compositor finds the real program behind its command and looks at who can change it:

| The program | What happens |
| --- | --- |
| Only root can change it and the `.desktop` file | It starts normally. It's part of the system, or a Flatpak with a sandbox of its own |
| Someone else can change it | It runs confined |
| Only root can change it, but someone else can change the `.desktop` file | It isn't listed or started |

The last row covers launchers in the home folder that run something like `sh`, `env`, `flatpak` or `distrobox`. Confined, they would all count as the same program and share its permissions.

A launcher in the home folder can't replace a system one with the same name.

## Links

`xdg-desktop-portal` starts the app for a link itself and can't confine anything, so innaticalOS hides home folder launchers from it. Links reach confined apps this way instead:

1. For each confined app that can open links or files, the compositor writes a launcher in `~/.local/share/innos/portals`.
2. That launcher only runs `innos-portal open` with the app's ID and the link.
3. `innos-portal` passes both to the compositor, which starts the app confined.

The compositor doesn't trust the launcher, so it checks again:

- The app has to be a confined one, and its store listing or launcher has to name that kind of link.
- For common links like web and mail, the person has to have chosen the app as their default.
- The link is passed as one argument that starts with its kind, like `acme:`, so it can't pass for an option.
- A system app comes first when both can open the same kind.

Confined apps and Flatpaks can't ask for this directly. They open links through the desktop portal.

## Apps from the store

Most store apps are Flatpaks. The ones that come from their developer as an AppImage or a `.deb` always run confined, even though only root can change them.

- **Checked:** `innos-confine` only keeps a download that has the hash the store lists.
- **Recorded:** what's installed is in `/var/lib/innos-apps`, which only root can change. To start an app, the compositor sends its ID and `innos-confine` looks up the rest, so nothing in the session can pass another program off as it.
- **Updated:** the record is replaced and the old version deleted. The app keeps its ID, files and permissions.
- **Removed:** the program is deleted, but each person's files and answers stay.

For a `.deb`, only the files are used:

- Its install scripts never run, and it isn't added to the system's packages.
- A user with no rights unpacks it, after the hash is checked. `innos-confine` places the files for `/usr` and `/opt`, without any setuid bits.
- The app sees them among the system's read-only files. The system's own win where both have one.
- They aren't sealed with fs-verity like an AppImage is, but only root can change them.

Some of these apps have a part that runs for everyone on the computer. [Services in apps](app-services.md) covers those.

## How a program is confined

`innos-confine` starts the program, and all of this is in place before its first instruction runs:

1. The program is copied to where only root can write and hashed on the way, so what was checked is what runs. The kernel seals the copy with fs-verity, unless it came as a `.deb`.
2. An AppArmor policy named `innos.app.<id>` is loaded. Every process the app starts gets the same label, and none can change it.
3. The app gets its own view of the computer. The system is read-only, its home folder is its own, and it can't see other programs, their files or their sockets.
4. System calls that reach around those walls are refused, like the ones for the shared kernel keyring.

The app's temporary folder is on disk and deleted when it ends. AppImages that can't mount themselves unpack there and can take 700 MB.

**On the session bus,** the label comes from the kernel, so a service can ask who is calling and never has to believe the caller. An app can only talk to the desktop portal and `com.innatical.os`. It may take any name that no service here uses, because most apps won't start without theirs, but other programs' messages to that name never reach it.

## Opening an app that's running

An app opened again while it runs starts in the space it already has. Many apps look for a running copy to pass a link to, and couldn't find it from a new space.

The first `innos-confine` keeps a socket in `/run/innos-confined` that only root can use. The second hands over its arguments and ends. If the app was updated meanwhile, the running version gets the link.

## Electron and Chromium

These apps put each web page in a sandbox that needs new user, process and network namespaces. The policy allows those three kinds and refuses the rest, because otherwise most Electron AppImages quietly turn their sandbox off.

Inside one, an app still can't mount anything, change network rules or reach anything new. The label and the system call rules stay with it.

## Opening and saving files

The desktop's file picker gives an app the one file the person picked, with no permission for its folder. An app doesn't see files picked for others.

Portals only do this for apps they know are confined, and they recognise Flatpaks. So each app has a `/.flatpak-info` it can't change, and `innos-confine` keeps the matching record in the person's runtime folder while the app runs.

A file opened with a confined app works the same way. The app can read and save it until the person signs out.

## The network

Each running app has a cgroup it can't leave, with nftables rules that match it.

| | Allowed |
| --- | --- |
| The internet, and the app itself | Yes |
| Services on this computer | No |
| Devices on the local network, over IPv4, IPv6 and multicast | No |
| Connections from this computer to the app | Yes, so signing in through a browser works |

`This computer` and `Local network` are permissions the person can turn on in Settings, but nothing asks for them yet. If the rules can't be loaded, the app doesn't start.

## How asking works

Documents, Downloads, Desktop, Pictures, Music and Videos each have an automount point in the app's home.

1. The app reaches inside one, and the kernel stops it there and tells `innos-confine`.
2. The desktop UI asks the person in a window of its own.
3. After a yes, the real folder is attached and the app carries on at full speed. After a no, the folder isn't there.

**An app can't answer for the person.** The window ignores clicks for its first 0.7 seconds, no key answers it, and other windows can't cover it. Closing it refuses without remembering.

Nothing else can answer either, because questions and answers use a private socket:

1. The compositor asks innos for it over the private connection it gets at sign-in.
2. innos starts `innos-confine` as a unit of its own, for that person, and passes back the socket.
3. The compositor says which file to start, and `innos-confine` opens it with that person's access.

When the socket closes, like at sign-out, the app ends. If there's nobody to ask, the answer is no for that time.

Answers are kept by app ID in `/var/lib/innos/permissions`, where apps can't write.

## Changing an answer

The App permissions page in Settings lists every confined app the person has opened. Each permission can be allowed or refused, and folders can go back to asking. It uses the same private connection, so only the desktop can change an answer, and only for the person signed in.

Changes count at once. A folder that's turned off is detached, and the network rules are replaced. If the app still has something open there, it can use it until it closes, and Settings offers to close the app.

Forgetting an app clears its answers but keeps its files.

## Who an app is

An app's ID decides which files and permissions it has. An AppImage can name the GitHub repository or website it comes from, and `innos-confine` asks that place whether it published this exact file. [Verified apps](../apps/verified-apps.md) explains what developers do.

| Who vouches for it | Its ID |
| --- | --- |
| A GitHub repository, with the hash of a release file | The repository's number, so it survives a rename |
| A website, in `/.well-known/innos-apps.json` | The app ID listed there, which has to start with the domain backwards |
| The store, for an app installed from it | `store-` and the ID it's listed with |
| Nobody | The hash of its contents |

- A program with no privileges makes the request, over HTTPS only. The answer is kept in `/var/lib/innos`, where apps can't write.
- If the place can't be reached and the person already has an app from it, the new version doesn't start. It would seem to have lost its files.
- The questions and Settings say who an app is from, and when a place says a file isn't its own.

**New versions of unverified apps** have a new ID each time. If the name is like that of one the person already has, the desktop asks whether it's a new version. A yes moves the files and permissions over, a no keeps them apart, and closing the question doesn't start the app. A verified app's files are never offered this way.

## Testing

`crates/innos-confine/tests/vm/vm.sh` boots Debian's kernel in QEMU and runs 60 attacks with and without confinement. It then checks that ordinary programs still work and who vouches for them.

The scripts in `crates/innos-confine/tests/desktop` run the real desktop in a VM. Set `PORT` to run several at once.

| Script | What it tests |
| --- | --- |
| `desktop.sh` | Opening an AppImage from Files and answering its questions with the mouse |
| `apps.sh` | The same with draw.io and Chromium, their own sandboxes, and saving files. It downloads both the first time |
| `launchers.sh` | Apps started from `.desktop` files |
| `links.sh` | Links opened in an app from the store |
| `settings.sh` | Changing what a running app may do |
| `versions.sh` | New versions of an app nobody vouches for |
| `store.sh` | Installing, updating and removing a store app |
| `package.sh` | The same with a `.deb` |
| `services.sh` | The same with an app that has a service |
| `confirm.sh` | The password prompt, from Settings and from an app |

The websites, GitHub and store in these tests only exist in the VM.

## What's left

Not built yet:

- Terminal should be one trusted app, where what you type reaches your files but not the keyring or other apps' private data. `sudo` would ask in a prompt the desktop draws.
- Something has to ask for `This computer` and `Local network`. Until then, apps that look for printers find none.
- The keyring has to check which app is asking.
- The camera and microphone go through PipeWire, which needs its own rules for each app.
- X11 apps need an X server each, because programs that share one can read each other's keys. For now apps get no X11 at all.
- Self-updating apps need a way to hand innos an update, because they can't replace their own file.
- Only AppImages can say where they come from. Other programs are known by their contents.

Known problems:

- A device on the local network with a public IPv6 address counts as the internet.
- A confined app that adds a launcher for itself doesn't show up anywhere, because the desktop only lists apps from the store.
- Programs outside a sandbox that open links without the desktop portal don't see confined apps.
- Saving a complete web page from Chromium loses its folder of images, because the picker only hands over one file.
- An app that fails right after it starts shows the person nothing.
- GitHub answers 60 requests an hour for each internet address, and checking an app takes at least two. People who share an address may have to wait.
- Nothing deletes an app's own files. Old versions of apps from outside the store also stay and take up space.
