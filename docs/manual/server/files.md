# Files on your server

Files shows what's on the server, not on the computer you're using. Your home folder is at the top of the sidebar, and drives are under Places. In a cluster, you can switch servers there too.

![The Files window, with the cluster's servers at the top of the sidebar](../images/server-files.webp)

- **To upload,** drag files into the window, or right-click and choose **Upload files**.
- **To download,** right-click and choose **Download**. A folder becomes an archive.
- **To keep something close,** drag it onto the home screen. It also stays in its folder.

## The rest of the server

Admins can open everything else under **Machine**. Changing the wrong file there can stop the server from working.

To show only one part of the server, set `files_root` in [the config file](config.md).

## The trash

You can put deleted files back for 30 days.

**Your home folder isn't backed up.** The trash isn't a backup, and [backups](backups.md) only cover services. Keep a second copy of anything you couldn't replace.

## Big files over innaticalCloud

innaticalCloud is speed limited and doesn't play videos. At home, `local.<your address>` [skips both limits](reaching.md#full-speed-at-home) once you turn it on. Tailscale skips them from anywhere.
