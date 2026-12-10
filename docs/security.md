# Security

Anyone who can administer innatical OS can run any container, so treat that account like root. Claiming a new server takes the setup code, which only root can read. Until you pick Cloud or running on your own during [setup](server.md#install), the page is on plain HTTP, but only to private addresses, and it never carries a password.

If you use Cloud:

- The link key stays on the server. Linking needs your approval in Cloud and again on the server.
- Remote access is one outgoing connection to our relay, which only passes encrypted traffic. The TLS key is made on the server and never leaves it.
- App ports are closed to your network unless you allow an app on it. Apps using host networking need that.
- Remote apps are private until you open them up. The dashboard is only for the linked account and asks for a recent sign-in.
- Over Cloud, the page at your address loads its code from innatical Cloud and calls this server's API as you, so using it means trusting Cloud's code. The page built into this repo is for setup and for your home network.
- Cloud traffic is speed limited and doesn't carry video. `local.<your address>` goes straight to the server at home over HTTPS without either limit. It's off by default because it puts your server's home network address in public DNS.
