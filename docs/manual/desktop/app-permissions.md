# What apps can see

Apps you download can't see your files until you allow it.

## When an app asks

![A question asking whether Acme.AppImage can use the Documents folder, with Don't Allow and Allow buttons](../images/desktop-ask.webp)

- **Allow** lets the app read, change and delete everything in that folder, and it won't ask again.
- **Don't Allow** hides the folder from the app.

Say no if the question surprises you. You can change your answer later.

To share just one file, pick it in the app's own Open window. The app then gets that file and nothing else.

## "Is this a new version?"

innaticalOS asks this when an unverified app has the same name as one you already have. Yes gives the new one the old one's files and permissions, so only say yes if you got both from the same place.

## Apps that run in the background

Some apps, like VPNs, keep a part running after you close them. That affects everyone on the computer, so an administrator has to allow it with their password. The app still opens if you say no.

If the question says the app can control the computer's network, it will see where everyone's internet traffic goes.

## Changing an answer

**Settings > App permissions** lists each app and what it can use.

![App permissions in Settings, listing Acme.AppImage as open now and allowed to use Documents](../images/desktop-permissions.webp)

If an app has something open in a folder you've just turned off, it keeps that until it's closed. There's a button to close it.

Apps can't reach printers, TVs and other things on your home network either. If one can't find your printer, turn on **Local network** for it here.

## Apps from Flathub

Most of what you install from Apps comes from Flathub, where each app has its own list of permissions. Those apps don't ask you these questions and aren't on that page.
