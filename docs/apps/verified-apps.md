# Verified apps

If you publish an AppImage, innaticalOS can check that it really came from you. You don't need an account with us. Your app names the GitHub repository or website it comes from, and innaticalOS asks that place whether it published this exact file.

It's worth doing, because a verified app stays the same app from one version to the next, and an update keeps its files and permissions. An app that isn't verified still runs, with the same limits, but people see "Unverified" next to it and are asked about every new version.

Being verified says who made an app. It doesn't say the app is safe.

## Say where your app comes from

innaticalOS reads the standard AppImage update information, which `appimagetool` writes with `-u`:

```sh
appimagetool -u "gh-releases-zsync|acme|editor|latest|Editor-*.AppImage.zsync" Editor.AppDir
```

Many AppImages already have this. Run yours with `--appimage-updateinformation` to see what it says.

## On GitHub

Attach the AppImage to a release in that repository, and you're done. GitHub keeps a SHA-256 of every release file, and innaticalOS looks for your app's hash there. You can rename or move the repository later, and it's still the same app.

- The repository has to be public, and the release can't be a draft.
- innaticalOS looks through the newest 300 releases.
- GitHub has no hashes for files uploaded before June 2025. Upload them again to verify them.
- Every app from one repository counts as the same app and shares its files and permissions. Give separate apps their own repositories, or use a website.

## On a website

Use `zsync|https://acme.com/Editor.AppImage.zsync` as the update information, and list the app at `https://acme.com/.well-known/innos-apps.json`:

```json
{
  "apps": [
    {
      "id": "com.acme.editor",
      "releases": {
        "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08": []
      }
    }
  ]
}
```

- `id` starts with the domain backwards. An app from `downloads.acme.com` needs an ID like `com.acme.downloads.editor`.
- `releases` has the SHA-256 of each AppImage, in lowercase. Keep the old ones listed, because people may still open them.
- You don't have to write `releases` by hand. `innship innos com.acme.editor *.AppImage` adds files to `innos-apps.json`, and without files it lists what you've published with [innship](https://github.com/innatical/ship).
- The file has to be served over HTTPS and be smaller than 16 MB.

Pick an ID you can keep. If it changes, innaticalOS sees a different app.

### Signing

Signing is optional. Without it, anyone who takes over your website can publish an update to your app. With it, they'd need your key as well. Make one with innship, and keep it somewhere other than the web server:

```sh
innship keygen --out innos.key --public innos.pub
INNSHIP_SIGNING_KEY=$(cat innos.key) innship innos com.acme.editor *.AppImage --sign
```

That adds the public key and a signature for each file:

```json
{
  "id": "com.acme.editor",
  "keys": ["<public key>"],
  "releases": { "<sha256>": ["<signature>"] }
}
```

Each signature is ML-DSA-65 over `innos-app/v1`, a newline, the ID, another newline and the hash.

Each computer remembers the keys that signed the app it has, and only accepts a new version signed by one of them. To change keys, run the command once with each, so releases are signed with both until people have updated. If the key is lost, new versions show up as unverified for everyone who already has the app.

## What people see

| What the place says | What people see |
| --- | --- |
| It published this file | "From acme.com" or "From github.com/acme/editor" |
| It didn't publish this file | "Unverified", and that the app says it's from there but isn't listed |
| Nothing, or the app doesn't name a place | "Unverified" |

innaticalOS asks once for each version and remembers a yes. It asks again after a week if the answer was anything else. If it can't reach the place and the person already has the app, the new version doesn't start until it can.
