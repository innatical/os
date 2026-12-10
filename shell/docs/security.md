# Shell security

On the ISO, innos doesn't listen on the network (`"listen": null`) and the desktop loads from `innos://desktop/`, not over the network.

## Seats

innos's sockets live in `/run/innos/seat/` and only root can open them. systemd connects them with `OpenFile=`:

| Socket | Goes to | Can |
| --- | --- | --- |
| `greeter.sock` | The sign-in screen | Start a desktop, read the setup code, make the first account |
| `session.sock` | One person's desktop | Act as that person, with its own session token (`/api/desktop/token`) |
| installer socket | The sign-in screen, on the live system | Drive `innos-installer` |

- innos opens `session.sock` when someone signs in at the screen, and removes it once systemd has connected. systemd doesn't expand `%i` in `OpenFile=`, so the path can't name the person.
- That connection is the session's only way in. The compositor asks it for a channel for `innos-shell-view` and `innos-shell-ui` (`INNOS_SHELL_CHANNEL`), and they ask that channel for a fresh connection per request. Running the shell's programs by hand gets nothing.
- A person's desktop refuses anyone else's token.
- Signing out, or innos stopping, closes the seat and its tokens, and the compositor ends the session when its channel closes.

## Inside a session

- Nothing secret is written to a file.
- The compositor, view and native shell make themselves undumpable, and the image sets `kernel.yama.ptrace_scope = 1`. The session's apps run as the same user but can't read their memory or take their connections.
- The installer's socket is root's too. The compositor forwards the install flow's `installer` requests over the sign-in screen's connection, so neither web pages nor apps can reach it.

## Development URLs

Any other URL, such as `https://innos.test:8090/` in `just desktop`, still loads normally. `INNOS_SHELL_TRUST` gives its certificate.
