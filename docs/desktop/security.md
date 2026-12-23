# Desktop security

On the ISO, innos doesn't listen on the network, and the desktop loads from `innos://desktop/`.

## Seats

innos's sockets are in `/run/innos/seat/`, root only. systemd hands them over with `OpenFile=`:

| Socket | Goes to | Can |
| --- | --- | --- |
| `greeter.sock` | The sign-in screen | Start a desktop, read the setup code, make the first account |
| `session.sock` | One person's desktop | Act as that person |
| diskd socket | The live system's sign-in screen | Drive `innos-diskd` |

- `session.sock` exists only from sign-in until systemd connects it. That connection is the session's only way in, so running the desktop's programs by hand gets nothing.
- A desktop refuses anyone else's token.
- Signing out, or innos stopping, ends the session.

## Inside a session

- Nothing secret is written to disk.
- The compositor, UI and `innos-portal` are undumpable, and `ptrace_scope` is 1, so apps can't read their memory.
- `innos-portal` talks to the compositor over a connection only it holds, and it can only open and close file pickers.
- Installer requests go through the sign-in screen's connection, so apps and web pages can't reach it.

## Passwords

Your keyring opens with your sign-in password combined with a secret only this computer's TPM can unseal, so someone with a copy of the disk can't guess the password elsewhere. When you sign in, innos unlocks it and keeps its key in memory until you sign out. Apps that store secrets through `org.freedesktop.secrets` use it from then on, so neither they nor the Secrets app can be read while you're signed out.

The Secrets app asks for your sign-in password each time you open it, even while you're signed in. It locks again when you close it, lock the screen or leave it unused for 5 minutes. Copied passwords are cleared from the clipboard after a minute.

If your password changes outside innos, for example with `passwd`, the Secrets app asks for your previous password once, or lets you approve with innaticalID, and from then on the keyring opens with your new one. On a new computer or after a TPM reset the keyring can only come back through innaticalID.
