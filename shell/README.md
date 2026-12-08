# innatical shell

A prototype of the desktop edition's shell: a Wayland compositor that shows the innatical desktop full screen and runs real Linux apps inside its windows. It's separate from `innos`, which still installs on any distribution without it.

## How it works

- `innos-shell` is the compositor, built on Smithay. It owns every window: where it is, its stacking order, whether it's minimized, maximized or snapped, and which one has focus. Dragging a window to an edge snaps it, and Ctrl+Alt+arrows snap the focused one.
- The desktop's views are the shell: the home screen, full screen beneath every window, and a view per desktop app window, such as Files or Settings. The compositor starts the program in `INNOS_SHELL_VIEW` for them on a private Wayland connection, so it's the only client that can be the shell. On the ISO that's `innos-shell-ui` from the closed frontend repo, which draws them natively with GPUI, the same way as the dock and bar, all in one process, including the welcome flow and the USB's installer. If it crashes, it draws in software (Mesa's lavapipe) for the rest of that login. `innos-shell-view` runs the same desktop in WPE WebKit and speaks the same bridge; it's for development against a separate innos (`just run`, `just desktop`) and stays on the image only for sign-in flows, not for drawing the desktop.
- `innos-shell-ui`, from the closed frontend repo, draws the dock and the top bar natively. The compositor starts it on its own private connection and bridge (`INNOS_SHELL_NATIVE` points at it) and shows its windows as layers, full screen above every window, each taking clicks only where it says it can. Without it there's no dock or bar.
- The compositor finds installed Linux apps from their `.desktop` files and icon themes, launches them, and matches their windows back to them.
- Apps that accept server-side decorations get a frame: the compositor draws the panel, its border, shadow and rounded corners, and clips the app to them, and a small transparent view on top of each one (`?frame=<id>`) renders the desktop's own collapsed window header, so its controls and menus are the real ones. The app fills the window below the header, edge to edge. Apps that insist on their own decorations get no frame, and their own title bars and edges move and resize them.

Each view gets `window.innos.shell`:

```js
await innos.shell.request({ type: "windows" });  // { windows: [...], focused }
await innos.shell.request({ type: "open", key: "files", url, route, state });  // opens a window view, or raises the one with that key
await innos.shell.request({ type: "open_layer", name: "dock" });  // asks the native shell's dock or bar to show
await innos.shell.request({ type: "focus", id: 1 });  // also minimize, maximize, restore, close and snap, with a layout
await innos.shell.request({ type: "input", rects: [{ x, y, w, h }] });  // a layer's clickable parts
await innos.shell.request({ type: "keyboard", take: true });  // a layer takes or gives back the keyboard
await innos.shell.request({ type: "apps" });  // [{ id, name, icon }] installed Linux apps
await innos.shell.request({ type: "launch", id: "foot" });
await innos.shell.request({ type: "wallpaper", image: "data:image/png;base64,..." });  // PNG, JPEG or WebP
innos.shell.on((event) => {});  // windows, plus state and route for a window view and shortcut for layers
```

A window view leaves out `id` to mean itself, and asks for `move` or `resize` when its header or edges are pressed. The home screen and layers get a `windows` event whenever any window changes.

The compositor draws the wallpaper, so the home screen doesn't have to repaint it when windows move.

The compositor scales by 2 on screens 2560 pixels wide or more, and the desktop and apps draw at that scale. `INNOS_SHELL_SCALE` sets it, as in `INNOS_SHELL_SCALE=2 just run`.

Only a view's top frame gets the bridge. The native handler is in its own script world, so iframes, such as app embeds, can't reach it.

On the ISO the view loads the desktop from `innos://desktop/` rather than over the network, and the distro's innos doesn't listen on the network at all (`"listen": null`). Nothing in a session can open innos's sockets: they're root's only (`/run/innos/seat/`), and systemd connects to them for the shell with `OpenFile=`, the sign-in screen to `greeter.sock` and each person's desktop to `session.sock`, which innos opens for that person when they sign in at the screen and removes once systemd has connected (systemd doesn't expand `%i` in `OpenFile=`, so the path can't name them). That connection is the session's only way in. The compositor asks it for a channel of their own for `innos-shell-view` and `innos-shell-ui` (`INNOS_SHELL_CHANNEL`), and they ask theirs for a fresh connection per request, so running the shell's programs by hand gets nothing. innos treats each socket as that seat: only the sign-in screen may start a desktop or read the setup code, and a person's desktop is handed its own session token (`/api/desktop/token`) and refuses anyone else's. Signing out, or innos stopping, closes the seat and its tokens, and the compositor ends the session when its channel closes. Nothing secret is written to a file. The compositor, the view and the native shell make themselves undumpable and the image sets `kernel.yama.ptrace_scope = 1`, so the session's apps, which run as the same user, can't read their memory or take their connections. The installer's socket is root's too and reaches the sign-in screen the same way. Any other URL, such as `https://innos.test:8090/` in `just desktop`, still loads normally, with `INNOS_SHELL_TRUST` for its certificate.

## Try it

Needs Docker and [just](https://just.systems). It runs in a Debian container with a virtual display.

```sh
just run
```

Then open `vnc://localhost:5900` (in Finder, Go > Connect to Server) with the password `innos`. You get a test page listing the windows, and a terminal. Open a test view, drag and snap the windows, and press ping to check the bridge.

`just run <url> <command>` loads another page and starts another app. `just shot` saves a screenshot to `shot.png`, `just logs` follows the logs and `just stop` stops it.

The container has no GPU, so everything renders in software and isn't representative of speed. WebKit's sandbox doesn't work in the container, so it's turned off there.

### With the real desktop

```sh
just desktop
```

starts an innos of its own (`just innos`, separate from your other test servers, set up with the account `shell` / `shell-test-password`) and runs the shell on its desktop. The desktop comes from the frontend's dev server, so run `bun run dev` in the frontend first, and edits hot reload in the shell. Sign in over VNC as above. `just desktop <command>` starts another app.

## Live ISO

```sh
just iso
```

builds `image/out/innos-shell-arm64.iso`, a Debian live image for arm64 with innatical OS on it. It sets innos up on its own and starts the installer (see Installing below). "Try innatical OS" in the boot menu starts the desktop instead, signed in as `demo` (password `innatical-demo`). Installed Linux apps, such as the foot terminal and Mousepad, are in the dock's search. The desktop is built from the frontend checkout next to this repo and signed with your desktop signing key, and innos comes from the `innos-dev` image that `just up` builds. Apps from the Store don't work yet because the image has no Docker. To run it in UTM on an Apple silicon Mac, create a new virtual machine, choose Virtualize and Linux, leave Apple Virtualization off, and pick the ISO as the boot image. Give it 4 GB of memory and keep the default display. `just vm` boots it in QEMU instead, at `vnc://localhost:5901`.

### On a PC from a USB stick

```sh
just iso-pc
```

builds `image/out/innos-shell-amd64.iso` for x86_64 PCs. It boots from USB on UEFI and on older BIOS firmware, and has firmware for Intel, AMD and NVIDIA graphics and common Wi-Fi and Ethernet chips. It boots straight to the innatical logo. Holding Shift or pressing Esc while it starts shows the boot menu, themed to match the desktop (`image/boot`, applied when the ISO is packaged, so changing it doesn't rebuild the base). The default entry picks the graphics driver on its own (`innos-gpu`): on NVIDIA cards from the RTX 20 and GTX 16 series on, NVIDIA's driver, and nouveau with Mesa's NVK and Zink otherwise, or if NVIDIA's driver can't load; Intel and AMD use the usual Mesa drivers. The menu also has "Try innatical OS" for the desktop without installing, and "Install with NVIDIA's driver" and "Install with open graphics drivers" to force either driver. NVIDIA's driver is the open kernel modules from NVIDIA's Debian repository, built with DKMS and signed with innatical's key. With Secure Boot on, the PC doesn't trust that key until it's enrolled, so the default entry falls back to nouveau; picking the NVIDIA entry once explains the one-time step: restart, confirm in the blue MOK manager with the password `innatical`, and from then on NVIDIA's driver loads with Secure Boot on. The key's certificate is `image/base/secure-boot.der`; the private key stays in `~/.config/innatical/secure-boot.key` (`just secure-boot-key` makes one) and never goes into the image. If no driver can drive the card, the shell falls back to the firmware's framebuffer and draws in software. On the DRM backend the compositor turns on explicit sync (`linux-drm-syncobj-v1`) when the driver supports it, which NVIDIA's driver does from version 555.

Write it to a stick with `just usb`. It only lists external, removable drives, asks you to type the one to erase, refuses drives over 256 GB unless you add `--force`, and ejects the stick when it's done. Plug it in, open the computer's boot menu (usually F12, F11, F8 or Esc at power on) and pick the USB stick.

To skip rewriting the stick after every change, build it once with `just iso-pc dev` and write it with `just usb image/out/innos-shell-amd64-dev.iso`. That image runs sshd, lets in the public keys from `~/.ssh` and your ssh agent as root, with no passwords accepted, and answers at `innos.local` on wired networks. With the PC booted from it, `just push` builds innos, the shell, the desktop and `image/layer`, copies them onto the PC and restarts innos and the shell. `just push 192.168.1.20` works if `innos.local` doesn't resolve. Pushed changes last until the PC restarts, which brings back what's on the stick. `just pc-logs` follows the PC's journal. Changes to `image/base`, like packages, the kernel or drivers, still need a new stick. Don't hand out a dev image.

### Installing

The stick is really an installer: the default entry opens a full-screen install flow (the shell's home view at `?install`), and "Try innatical OS" boots the live desktop instead. The flow talks to `innos-installer`, a root service started from a socket only on the live system. Its socket is root's only; systemd connects to it for the sign-in screen, and the compositor forwards the view's `installer` bridge requests over that connection, so neither web pages nor apps can reach it.

It lists the disks except the stick, with the systems os-prober finds on them, and offers to erase a disk, use free space on a GPT disk, or shrink an NTFS or ext4 partition to make room (BitLocker volumes can't be shrunk from Linux, so it says to shrink them in Windows first). It needs 20 GB. Next to another system it reuses that disk's EFI partition and shows the boot menu (with a Windows entry when Windows is on the disk); on an erased disk the menu stays hidden unless Shift is held. It adds a 1 GB `/boot` and the root partition. With a TPM 2.0 chip, root is LUKS2 sealed to the TPM (PCR 7, the Secure Boot state) and unlocks by itself, with a recovery key shown once, as text and a QR code. Without a TPM, it installs unencrypted.

Installed systems are image based, like the USB. Root is btrfs (zstd compressed) with the subvolumes `@system`, `@state`, `@home`, `@containers` and `@snapshots`. The installer copies the image's squashfs layers into `@system/<version>` instead of unpacking them. At boot a dracut module (`image/layer/usr/lib/dracut/modules.d/95innatical`) mounts them read only, puts an overlay on top with `@state` as the writable layer (in practice `/etc` and `/var`), makes `/usr` read only, and mounts `@home` and `@containers` (`/var/lib/containers`). There's no apt: software comes with the image, and distrobox (with podman) gives a regular Linux environment. The boot menu is written by the installer, not `update-grub`: one entry per kept version, themed like the USB's (`image/boot`). Each version has its own kernel and dracut initramfs in `/boot/innatical/<version>`, and `/boot/innatical/settings` holds the machine's kernel arguments. The image's version is the build time, in `/usr/lib/innatical/version`. The installer also gives the install fresh ssh host keys and machine ID and locks root's password. On first start an installed system opens a welcome flow instead of the sign-in screen. A desktop install never asks for a setup code: innos starts it ready to set up, and only the sign-in screen's seat may make the first account, so the welcome flow makes it directly, then offers to link innatical Cloud, which can be skipped. Only the USB makes the `demo` account.

`innos-installer apply <iso>` on an installed system installs a newer image next to the running one. It copies the layers, snapshots `@state` into `@snapshots`, builds that version's initramfs and makes it the default boot entry, with the running version kept as "innatical OS, previous version". Older versions are removed. There's no update feed yet.

`just vm` gives the VM a blank 40 GB disk (`image/out/disk.qcow2`), a software TPM and saved UEFI variables. After installing, `just vm no` boots it without the stick. Delete `image/out/disk.qcow2` and `image/out/vars.fd` to start over.

The image is two layers. `image/base` is Debian with everything installed, built with live-build only when something in that folder changes, and kept in `image/out/base`. `image/layer` and the freshly built innos, shell and desktop go into a small squashfs on top, so most rebuilds take seconds after compiling. Delete `image/out/base` to rebuild the base from scratch.

On the ISO the shell drives the screen and input itself, through DRM and libinput in a logind seat session, and draws the pointer. Ctrl+Alt+F1 to F12 switch virtual terminals. Under X11 or another Wayland compositor, as in the dev container, it opens as a window instead. With several screens connected it drives all of them, side by side from left to right. The first is the main screen, with the home screen, top bar and dock; a built-in laptop panel goes first, and `INNOS_SHELL_PRIMARY=HDMI-A-1` (a connector name from the log) picks another. The others show the wallpaper and windows. Windows open on the screen with the pointer, maximize and snap within their screen, and move to another one when dragged there. Screens plugged in after it starts aren't picked up yet. If the VM's GPU can't allocate buffers, `innos-shell-view` hides it from WebKit and WebKit draws in software.

The image is for development: root has no password and there's a root shell on the serial port.
