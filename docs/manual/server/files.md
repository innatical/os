# Files on your server

Files shows what's on the server, not what's on the computer you're using. Your home folder is at the top of the sidebar, and the server's drives are under Places. In a cluster, you can switch between servers there too.

![The Files window, with the cluster's servers at the top of the sidebar](../images/server-files.webp)

To put something on the server, drag it into the window or right-click and choose **Upload files**. To get something back, right-click it and choose **Download**. A folder downloads as an archive.

To keep a file or folder within reach, drag it onto the home screen, or right-click it and choose **Add to home screen**. The file itself stays in its folder.

## The rest of the server

Admins can open everything else under **Machine**. Files checks with you before it opens anything outside your home folder and your drives, because changing the wrong file there can stop the server from working.

If you'd rather the app only showed one part of the server, set `files_root` in [the config file](config.md).

## The trash

Deleted files wait in the trash for 30 days, and you can put them back until then. It isn't a backup, and files in your home folder aren't covered by the [backups](backups.md) of your services either, so keep a second copy of anything you couldn't replace.

## Big files over innaticalCloud

Traffic through innaticalCloud is speed limited, and videos don't play through it. At home, open the server at `local.<your address>` to skip both limits. [Reaching your server](reaching.md) explains how to turn that on. Tailscale skips them from anywhere.
