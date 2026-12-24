# Installing innaticalOS

Installing takes about ten minutes. You need a computer with at least 20 GB to spare and a USB stick of 8 GB or more, and everything on the stick gets erased.

Back up anything you care about before you start. The installer is careful, but no installer can protect your files from a power cut while it's resizing a disk.

## Make the USB

Open the innaticalOS installer app on the computer you have now and choose **Make a USB installer**. It downloads the latest version and writes it to the stick for you.

Then plug the stick into the computer you want innaticalOS on and turn it on while pressing its boot menu key. That's often <kbd>F12</kbd>, <kbd>F11</kbd> or <kbd>Esc</kbd>. Pick the USB from the list, and if it's there twice, pick the entry that starts with "UEFI".

## Try it first

Choose **Try it first without installing** to use the desktop straight from the stick. Nothing on the computer changes, and it's a good way to check that Wi-Fi, sound and the screen work. Whatever you do in there is gone after a restart.

![The installer's first screen, with buttons to continue, try it first, or repair an installed system](../images/install-start.webp)

## Choose where it goes

The installer shows every disk along with what it can do with it:

![The installer asking where innaticalOS should go, with two disks to choose from](../images/install-disk.webp)

- **Erase this disk and install** gives innaticalOS the whole disk and deletes everything on it.
- **Install next to** another system shrinks that system to make room. Its files stay, and you pick which one to start from then on.
- **Use the free space** leaves everything on the disk alone.

![A choice between erasing a disk and installing next to Windows, with a slider for how much space innaticalOS gets](../images/install-how.webp)

If Windows is on the disk, it has to be properly shut down first. Hold <kbd>Shift</kbd> while you choose Shut down in Windows, then start from the stick again. A drive that uses BitLocker can only be shrunk from inside Windows, with Disk Management or with the installer app.

![The last screen before installing, which says what will happen to the disk](../images/install-review.webp)

## Without a USB stick

On a Windows computer, the installer app can also install innaticalOS next to Windows with no stick at all. It makes room, restarts into the installer, and cleans up after itself once you're done. It never erases anything in this mode. It works on Linux as well, but that's still experimental.

## The recovery key

Your disk is encrypted, and at the end the installer shows you eight words. Write them down on paper and keep them somewhere other than the computer. You'll probably never need them, but when you do, nothing else will work. [Your disk and the recovery key](recovery-key.md) explains when that happens.

![The recovery key, shown as eight numbered words](../images/install-key.webp)

## The blue screen on the first restart

Some computers show a plain blue screen about a key when they restart for the first time. It's asking whether to trust innaticalOS's startup files, and it only happens once.

1. Press any key, then choose **Enroll MOK**.
2. Choose **Continue**, then **Yes**.
3. Type `inn` in lowercase as the password. Nothing shows while you type.
4. Choose **Reboot**.

After that you make your account, pick your time zone, choose a look, and you're in.
