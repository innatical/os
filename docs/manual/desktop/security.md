# How it protects you

innaticalOS keeps other people and other programs away from what's yours. Here's what that covers, and where it stops.

## If someone takes the computer

Your disk is encrypted, so taking it out and reading it somewhere else doesn't work. On most computers a security chip also checks that nobody has changed the way it starts. [Your disk and the recovery key](recovery-key.md) explains which kind you have.

Your saved passwords need your sign-in password as well, even from someone who gets past the disk. [Saving passwords](passwords.md) has more.

A computer that's on and unlocked is open to whoever sits down at it, so [lock it](people.md) when you walk away.

## Apps

Apps you download have to ask before they can use your files. [What apps can see](app-permissions.md) explains the questions.

What you type in the terminal is different. A command there can do anything you can, so only paste one if you know what it does.

## The network

The desktop itself doesn't accept connections from the network, and nobody can sign in from another computer. The SSH server is installed but off. If an admin turns it on, that changes, so use a strong password or keys.

## Other people on the same computer

Everyone's files are separate, but an admin can do anything, including reading them. Only make someone an admin if you'd trust them with everything on the computer.

## Reporting a problem

Please don't open a public issue for a security problem. [Report it privately on GitHub](https://github.com/innatical/os/security/advisories/new) instead.
