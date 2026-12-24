# When something goes wrong

## An app won't open or keeps closing

Close it from the dock and open it again. If that doesn't help, check for an update in the Library, then try uninstalling and installing it again. An AppImage that never opens may need something apps like it can't use here yet, such as the camera, the microphone or an older kind of window. Look for the same app in Apps, where it may work.

## The computer is slow

Open **Stats** and look at **Processes**, which lists what's using the processor and memory. Usually one app is responsible, and closing it is enough.

## It asks for a recovery key

Type the eight words you wrote down when you installed it. [Your disk and the recovery key](recovery-key.md) explains why it's asking.

## It stopped starting after an update

Give it a moment, because it tries three times and then goes back to the last version by itself. If it doesn't, turn it on while holding <kbd>Space</kbd> and pick the older version.

## It won't start at all

Your USB stick can repair it. Start from the stick, choose **Repair or update an installed system**, and unlock the disk with your recovery key or password. The repair puts the system files back and leaves your files, apps, accounts and Wi-Fi networks where they are.

The stick has to be at least as new as what's installed, so make a fresh one if it's been a while. If the computer still misbehaves after a repair, run it again with **Also reset system settings** turned on.

## NVIDIA graphics

If games are slow on an NVIDIA card and the home screen mentions finishing the setup, your computer still has to approve the driver. Restart, and on the blue screen choose **Enroll MOK**, **Continue**, then **Yes**. The password is `inn` in lowercase, and nothing shows while you type it.

## You forgot your password

There's no button to reset it, because your password is part of what protects your files. If someone else is an admin on the computer, they can still sign in to their own account and copy your files out for you.

## Telling us

If you've found a bug, please [open an issue](https://github.com/innatical/os/issues). Say what you did, what you expected and what happened instead. The version number from **Settings > About** helps a lot.
