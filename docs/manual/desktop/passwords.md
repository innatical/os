# Saving passwords

**Secrets** keeps logins, cards, notes, SSH keys and identities. It can also make the six-digit codes that websites ask for when you sign in, so you don't need a second app for those.

It asks for your sign-in password each time you open it, even though you're already signed in. That way, someone who sits down at your unlocked computer can't read everything in it. It locks again when you close it, when you lock the screen, and after five minutes without use. Anything you copy from it is cleared from the clipboard after a minute.

![The Secrets app with the Personal vault open](../images/desktop-secrets.webp)

## Adding a login

Choose **Personal** in the sidebar and add an item. If a site gives you a setup key or an `otpauth://` link for one-time codes, paste it into the login and the current code shows up next to the password.

![Adding a login, with fields for its title, username, password and one-time code](../images/desktop-login.webp)

When you change a password, the item keeps the earlier ones. That has saved plenty of people who changed a password on a site and then found the change didn't go through.

## Sharing

Make a new vault for things more than one person needs, then choose who can open it. If you remove someone later, they lose access right away. They may have written something down while they had it, so change the passwords that matter.

## If you change your sign-in password

Your saved passwords follow it, and you won't notice a thing. If the password was changed some other way, like with `passwd` in a terminal, Secrets asks for your previous password once.

## If it won't open

Your saved passwords are tied to this computer's security chip as well as to your password. A firmware update or a cleared chip can break that tie. If you've connected an innaticalID, choose **Unlock with innaticalID** and approve it on another device.

If you haven't, there is no other way in, and that includes us. It's the best reason to [connect one](people.md) before you need it.
