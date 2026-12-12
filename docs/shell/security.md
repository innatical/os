# Shell security

On the ISO, innos doesn't listen on the network, and the desktop loads from `innos://desktop/`.

## Seats

innos's sockets are in `/run/innos/seat/`, root only. systemd hands them over with `OpenFile=`:

| Socket | Goes to | Can |
| --- | --- | --- |
| `greeter.sock` | The sign-in screen | Start a desktop, read the setup code, make the first account |
| `session.sock` | One person's desktop | Act as that person |
| installer socket | The live system's sign-in screen | Drive `innos-installer` |

- `session.sock` exists only from sign-in until systemd connects it. That connection is the session's only way in, so running the shell's programs by hand gets nothing.
- A desktop refuses anyone else's token.
- Signing out, or innos stopping, ends the session.

## Inside a session

- Nothing secret is written to disk.
- The compositor and UI are undumpable, and `ptrace_scope` is 1, so apps can't read their memory.
- Installer requests go through the sign-in screen's connection, so apps and web pages can't reach it.
