# Reaching your server

There are three ways to reach a server, and you can use more than one.

| | Works from | You need |
| --- | --- | --- |
| Your own network | Home | Nothing |
| innaticalCloud | Anywhere, in any browser | An innaticalID |
| [Tailscale](tailscale.md) | Anywhere, on your own devices | A Tailscale account |

![Your own network goes straight to the server, a browser goes through innaticalCloud, and your devices go through Tailscale](../images/reach.webp)

If you want to open things from a phone or a borrowed computer, use innaticalCloud. If you'd rather not depend on us, or you move a lot of data around, use Tailscale.

## innaticalCloud

Your server gets an address like `home.innatical.cloud`, and each service gets one in front of it, like `photos.home.innatical.cloud`. You don't open any ports. The server makes one outgoing connection to our relay, and visitors come back through it.

The traffic is encrypted between the browser and your server, and we don't have the key. Services stay private until you share them.

It's meant for using your services, not for heavy traffic, so it's speed limited and doesn't carry video.

### Full speed at home

Turn on the local address in **Settings > innaticalCloud**. When you're home, `local.<your address>` goes straight to the server with no limits. It needs port 443 on the server.

This puts your server's home network address in public DNS. Nobody can reach that address from outside, but it's a detail about your network that anyone could look up, so it's off until you turn it on.

## Keeping your own accounts

A server with its own accounts can still link to innaticalCloud. Open **Settings > innaticalCloud** and link it. People can then link their innaticalID in **Settings > Account** and sign in with either one.

Linking doesn't open the server to the internet. **Cloud hosting** is the part that gives it an address, and it's a separate switch that starts off.

If innaticalCloud can't be reached, passwords keep working.

## Switching over completely

These change how the whole server is reached:

```sh
sudo inn os use-local
sudo inn os use-cloud
```

Your services and their data stay as they are.
