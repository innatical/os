# Security

An admin can run any container, so treat that account like root. Claiming a server takes the setup code, which only root can read. Until [setup](server.md#install) is done, the page is plain HTTP on private addresses only, and never sends a password.

With Cloud:

- The link key stays on the server, and linking needs approval in Cloud and on the server.
- Remote access is one outgoing connection to our relay, which only sees encrypted traffic. The TLS key never leaves the server.
- Service ports are closed to your network unless you allow them.
- Remote services are private until you share them. The dashboard needs a recent sign-in.
- The page at your Cloud address loads its code from Cloud, so you're trusting Cloud's code.
- Cloud traffic is speed limited and carries no video. `local.<your address>` skips both limits at home, but puts your home address in public DNS, so it's off by default.
- Tailscale works without Cloud, and Cloud never learns the server's tailnet address. Anyone on your tailnet can open services at their tailnet names without signing in, so only share your tailnet with people you trust. The control panel still asks you to sign in. On a linked server that sign-in goes through Cloud, which only returns you to a tailnet name the server has signed. The OAuth client is shared with the other servers in your cluster and only sent to Tailscale.
