# What apps can see

An app you download shouldn't be able to read your tax documents just because you opened it. Apps on innaticalOS run apart from each other and from your files, and they ask when they need more.

## When an app asks

You might see a question like "Acme.AppImage wants to use your Documents folder". If you allow it, the app can read, change and delete everything in that folder, and it won't ask again. If you don't, the app carries on as if the folder weren't there.

![A question asking whether Acme.AppImage can use the Documents folder, with Don't Allow and Allow buttons](../images/desktop-ask.webp)

Say no if the question surprises you. You can always change your mind later, and an app that really needs the folder will tell you.

You don't have to allow a whole folder to open a single file. When you pick a file in an app's own Open window, the app gets that file and nothing around it.

## "Is this a new version?"

An app that nobody vouches for can look like a brand new app each time you download a new version. When innaticalOS notices that the name matches one you already have, it asks. Say yes only if you got both from the same place, because yes hands the new one the old one's files and permissions.

## Apps that run in the background

A few apps, like VPNs, need a part of themselves to keep running after you close the window. That affects everyone who uses the computer, so an administrator has to allow it with their password. If the question says the app can control this computer's network, it will be able to see where everyone's internet traffic goes. The app still opens if you say no, and Settings lists these apps separately so you can turn that part on or off later.

## Changing an answer

**Settings > App permissions** lists these apps and what each one can use. Changes count right away. If the app still has something open in a folder you've just turned off, it keeps that until it's closed, and there's a button to close it.

![App permissions in Settings, listing Acme.AppImage as open now and allowed to use Documents](../images/desktop-permissions.webp)

Printers, TVs and other things on your home network are blocked too, and apps can't ask for those yet. If an app can't find your printer, turn on **Local network** for it here.

## Apps from Flathub

Most of what you install from Apps comes from Flathub, where apps carry their own list of what they're allowed to use. They don't ask you these questions, and they don't show up on that settings page.
