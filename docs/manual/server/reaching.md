# Reaching your server

There are three ways to reach a server, and you can use more than one.

| | Works from | You need | Good for |
| --- | --- | --- | --- |
| Your own network | Home | Nothing | Using it at home |
| innaticalCloud | Anywhere, in any browser | An innaticalID | Phones and borrowed computers |
| [Tailscale](tailscale.md) | Anywhere, on your own devices | A Tailscale account | Moving lots of data, or not depending on us |

![Your own network goes straight to the server, a browser goes through innaticalCloud, and your devices go through Tailscale](../images/reach.webp)

## innaticalCloud

Your server gets an address like `home.innatical.cloud`, and its services get ones like `photos.home.innatical.cloud`. You don't open any ports.

- Traffic is encrypted between the browser and your server, and we don't have the key.
- Services stay private until you share them.
- It's speed limited and doesn't carry video.

### Full speed at home

Turn on the local address in **Settings > innaticalCloud**. At home, `local.<your address>` then goes straight to the server with no limits. It needs port 443 on the server.

This puts your server's home network address in public DNS. Nobody can reach that address from outside, but anyone can look it up.

## Keeping your own accounts

A server with its own accounts can link to innaticalCloud too, in **Settings > innaticalCloud**. People can then link their innaticalID in **Settings > Account** and sign in either way. Passwords keep working when innaticalCloud can't be reached.

Linking doesn't put the server on the internet. **Cloud hosting** does that, and it's a separate switch that starts off.

## Switching over completely

These change how the whole server is reached. Your services and data stay as they are.

```sh
sudo inn os use-local
sudo inn os use-cloud
```
