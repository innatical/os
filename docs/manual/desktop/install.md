# Installing innaticalOS

Installing takes about ten minutes. You need a computer with at least 20 GB to spare and a USB stick of 8 GB or more. Everything on the stick gets erased.

**Back up your files first.** A power cut while a disk is being resized can damage them.

## Make the USB

1. Open the innaticalOS installer app on the computer you have now and choose **Make a USB installer**.
2. Plug the stick into the computer you want innaticalOS on.
3. Turn that computer on while pressing its boot menu key, which is often <kbd>F12</kbd>, <kbd>F11</kbd> or <kbd>Esc</kbd>.
4. Pick the USB from the list. If it's there twice, pick the one that starts with "UEFI".

## Try it first

Choose **Try it first without installing** to check that Wi-Fi, sound and the screen work. Nothing on the computer changes, and whatever you do there is gone after a restart.

![The installer's first screen, with buttons to continue, try it first, or repair an installed system](../images/install-start.webp)

## Choose where it goes

![The installer asking where innaticalOS should go, with two disks to choose from](../images/install-disk.webp)

| Choice | What happens to the disk |
| --- | --- |
| **Erase this disk and install** | Everything on it is deleted |
| **Install next to** another system | That system shrinks but keeps its files, and you pick which one to start |
| **Use the free space** | Everything on it stays as it is |

![A choice between erasing a disk and installing next to Windows, with a slider for how much space innaticalOS gets](../images/install-how.webp)

If Windows is on the disk, two things can get in the way:

- **Windows isn't fully shut down.** Hold <kbd>Shift</kbd> while you choose Shut down in Windows, then start from the stick again.
- **The drive uses BitLocker.** Shrink it from inside Windows, with Disk Management or the installer app.

The last screen shows what will happen before anything does.

![The last screen before installing, which says what will happen to the disk](../images/install-review.webp)

## Without a USB stick

On Windows, the installer app can install innaticalOS next to Windows without a stick. It never erases anything this way. It works on Linux too, but that's still experimental.

## The recovery key

Your disk is encrypted. At the end, the installer shows eight words that can unlock it. Write them on paper and keep them away from the computer, because there may be a day when [nothing else works](recovery-key.md).

![The recovery key, shown as eight numbered words](../images/install-key.webp)

## The blue screen on the first restart

Some computers ask once whether to trust innaticalOS's startup files.

1. Press any key, then choose **Enroll MOK**.
2. Choose **Continue**, then **Yes**.
3. Type `inn` in lowercase as the password. Nothing shows while you type.
4. Choose **Reboot**.

After that you make your account, and you're in.
