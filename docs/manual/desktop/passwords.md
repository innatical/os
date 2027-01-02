# Saving passwords

**Secrets** keeps logins, cards, notes, SSH keys and identities. It also makes the six-digit codes that websites ask for.

![The Secrets app with the Personal vault open](../images/desktop-secrets.webp)

You enter your sign-in password each time you open it. It locks when you close it, when the screen locks, and after five minutes without use. Anything you copy leaves the clipboard after a minute.

## Adding a login

Choose **Personal** in the sidebar and add an item. For one-time codes, paste the site's setup key or `otpauth://` link into the login.

![Adding a login, with fields for its title, username, password and one-time code](../images/desktop-login.webp)

Click a value to copy it. When you change a password, the item keeps the old ones in case you need them.

Logins with an easy or reused password have a warning next to them. Choose **to change** at the top to see only those.

## Sharing

Make a new vault and choose who can open it.

If you remove someone, they lose access right away. They may have copied something before that, so change the passwords that matter.

## If you change your sign-in password

Secrets follows along by itself. If the password was changed another way, like with `passwd`, Secrets asks for the previous one once.

## If it won't open

A firmware update or a cleared security chip can lock you out of your saved passwords. Choose **Unlock with innaticalID** and approve it on another device.

Without an innaticalID there's no other way in, and we can't help either. [Connect one](people.md#your-innaticalid) before you need it.
