# When something goes wrong

## An app won't open or keeps closing

1. Close it from the dock and open it again.
2. Update it in the Library.
3. Uninstall it and install it again.

Some AppImages need things they can't use here yet, like the camera, the microphone or an older kind of window. Look for the same app in Apps instead.

## The computer is slow

Open **Stats** and look at **Processes**. Usually one app is responsible, and closing it is enough.

## It asks for a recovery key

Type the eight words you wrote down when you installed it. [Your disk and the recovery key](recovery-key.md) explains why it's asking.

## It stopped starting after an update

It tries three times and then goes back to the last version by itself. If it doesn't, hold <kbd>Space</kbd> as it starts and pick the older version.

## It won't start at all

Your USB stick can repair it. The stick has to be at least as new as the installed version, so make a fresh one if it's old.

1. Start from the stick and choose **Repair or update an installed system**.
2. Unlock the disk with your recovery key or password.

Your files, apps, accounts and Wi-Fi networks stay. If it still misbehaves, repair it again with **Also reset system settings** turned on.

## NVIDIA graphics

If games are slow and the home screen mentions finishing the setup, the driver still needs your approval.

1. Restart, and on the blue screen choose **Enroll MOK**, **Continue**, then **Yes**.
2. Type `inn` in lowercase as the password. Nothing shows while you type.

## You forgot your password

It can't be reset, because it's part of what protects your files. Another admin on the computer can still sign in to their own account and copy your files out for you.

## Telling us

Please [open an issue](https://github.com/innatical/os/issues). Say what you did, what you expected and what happened instead, and include the version from **Settings > About**.
