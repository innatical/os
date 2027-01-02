# Reaching your server

There are three ways to reach a server, and you can use more than one.

| | Works from | You need | Good for |
| --- | --- | --- | --- |
| Your own network | Home | Nothing | Using it at home |
| innaticalCloud | Anywhere, in any browser | An innaticalID | Phones and borrowed computers |
| [Tailscale](tailscale.md) | Anywhere, on your own devices | A Tailscale account | Phone and TV apps, or not depending on us |

![Your own network goes straight to the server, a browser goes through innaticalCloud, and your devices go through Tailscale](../images/reach.webp)

## innaticalCloud

Your server gets an address like `home.innatical.cloud`, and its services get ones like `photos.home.innatical.cloud`. You don't open any ports.

- Traffic is encrypted between the browser and your server, and we don't have the key.
- Services stay private until you share them.
- Our relay is speed limited and doesn't carry video or screens. Those go over a direct connection.

### Direct connections

After you sign in, your browser and your server connect straight to each other when they can. Video, screens and big files then go at your home internet's full speed, and nothing is opened on your router. innaticalCloud only introduces the two.

- You have to be signed in with your innaticalID. Services that are open to anyone work without that, but without video. Add `/_innos/sign-in` to the service's address to sign in.
- It works in browsers. Apps for phones and TVs can't use it, so [allow the service on your home network](services.md#who-can-open-a-service) for those, or use [Tailscale](tailscale.md) when you're away.
- Services opened this way can't work offline or send browser notifications.
- Some work, school and mobile networks block it. Pages still open there, but video and screens don't play.

## Adding it to your home screen

You can keep your server on your phone like an app. It gets its own icon and opens without the browser's bars.

- **iPhone and iPad:** Open your server in Safari, tap **Share**, then **Add to Home Screen**. You sign in once more the first time you open it.
- **Android and computers:** Open your server's innaticalCloud address in Chrome, then choose **Install** from the menu.

It still needs a connection to your server to open.

## Keeping your own accounts

A server with its own accounts can link to innaticalCloud too. An admin chooses **Set up** in **Settings > Account**, and **Cloud** then stays in the sidebar. People can link their innaticalID in **Settings > Account** and sign in either way. Passwords keep working when innaticalCloud can't be reached.

If you have a cluster, link it from any of its servers. The whole cluster is linked at once, and shows up in innaticalCloud under its own name.

Linking doesn't put the server on the internet. **Access from innaticalCloud** does that, and it's a separate switch that starts off.

## Turning off access from innaticalCloud

Every linked server has the **Access from innaticalCloud** switch in **Settings > Cloud**, however it was set up. When it's off, the `innatical.cloud` address stops working.

If you set the server up with innaticalCloud, add it to [Tailscale](tailscale.md) before you turn this off. You then open it at its Tailscale name and still sign in with your innaticalID. Tailscale has to stay on until you turn access back on.
