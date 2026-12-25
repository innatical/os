# Domains and public sites

To put a service on the internet at an address of your own, you need two things. The first is a domain. The second is an **entry**, which is a server that visitors arrive at. It passes them on to healthy copies of the service, wherever those are running, and gets and renews the certificates.

![A visitor reaches an entry, which passes the request to a healthy copy of the service](../images/domains.webp)

## Setting up an entry

Open **Deploy**, then **Traffic**, and turn on a server you want visitors to arrive at. It starts listening on ports 80 and 443. Point your domain at that server's public address with an A record, and forward both ports to it if it's behind a router. If the server has a public IPv6 address too, add it with an AAAA record. If your domain is on Cloudflare, innaticalOS can [make these records for you](#letting-innaticalos-look-after-dns).

![Traffic in Deploy, with nova turned on as an entry that listens on ports 80 and 443](../images/server-traffic.webp)

Use two entries if you can, and list both addresses in DNS. Visitors then still get through when one is offline.

An entry can run other services as well. If you'd rather it only handled traffic, turn on **Entry only**.

## Giving a service its domain

In the deploy file:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
domains = ["example.com", "www.example.com"]
```

For a service from the store, add the domain on its page in **Apps**, or run `inn os services domain wiki wiki.example.com`.

To limit, block or redirect visitors, or have them sign in first, see [Controlling who gets in](visitors.md).

## Splitting a domain by path

Add a path to send part of a domain to another service:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
domains = ["example.com"]

[services.api]
image = "ghcr.io/acme/api:1.4"
port = 3000
domains = ["example.com/api"]
```

Here `api` gets `example.com/api` and everything below it, and `web` gets the rest. `/apis` isn't below `/api`, so it goes to `web`. When several paths match, the longest one wins. The service sees the full path, so `api` is asked for `/api/users` and not `/users`.

On a domain that's split like this, a request with `.` or `..` in its path is refused. Browsers work those out before they ask, so visitors won't notice.

Two [projects](projects.md#what-projects-share) can only use the same domain if the main file allows it.

## Wildcards

`*.example.com` covers every name one level below `example.com`, like `acme.example.com`. It doesn't cover `example.com` itself or `a.b.example.com`. If another service has the exact name, visitors to that name go there instead.

```toml
[services.tenants]
image = "ghcr.io/acme/tenants:1.4"
port = 3000
domains = ["*.example.com"]
dns = "${CLOUDFLARE_TOKEN}"
```

A certificate for a wildcard has to be proven through DNS, so the service needs `dns`, which is explained next. It also works with [a certificate of your own](#using-your-own-certificate), or through a tunnel, where Cloudflare brings the certificate.

## Letting innaticalOS look after DNS

If your domain is on Cloudflare, `dns` keeps its records for you:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
domains = ["example.com", "www.example.com"]
dns = "${CLOUDFLARE_TOKEN}"
```

It names a [secret](secrets.md) that holds a Cloudflare API token with DNS Edit on just the zones you use. Don't list it in the service's own `secrets`. Services in the same project should all name the same one.

Every domain then points at all of your entries with open ports, over IPv4 and IPv6. When you add an entry or its address changes, the records follow. An entry that's offline for 10 minutes is taken out until it's back, unless it's the last one.

To find an entry's public address, innaticalOS asks Cloudflare which address the entry connects from. If your provider sends outgoing traffic from a different address than visitors use, make the records yourself instead.

innaticalOS never touches a record it didn't make. If a domain already has one, **Traffic** says so. Delete it, and innaticalOS makes its own within a minute.

### Other DNS providers

If your domain isn't on Cloudflare, say where it is:

```toml
dns = { provider = "route53", key = "${DNS_KEY}" }
```

| `provider` | What the secret holds |
| --- | --- |
| `digitalocean` | An API token that can read and change domains |
| `route53` | An AWS access key, as its ID and its secret with a colon between them. It needs `route53:ListHostedZones`, `route53:ListResourceRecordSets` and `route53:ChangeResourceRecordSets` |
| `google` | The key file of a Google Cloud service account with the DNS Administrator role |
| `azure` | What `az ad sp create-for-rbac --json-auth` prints, for a service principal with the DNS Zone Contributor role |

These have no place for notes on a record, so innaticalOS adds a `TXT` record like `_innos.example.com` next to its own ones to tell them apart.

For any other place, you can [write a provider](dns-providers.md).

## Using your own certificate

Entries get certificates by themselves. If you have to use one from your company or another authority, put it in a [secret](secrets.md) and name the secret:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
domains = ["example.com"]
certificate = "${WEB_CERTIFICATE}"
```

The secret holds the certificate, any certificates between it and its authority, and the private key, one after the other as PEM. It has to cover all of the service's domains. When you change the secret, entries use the new certificate within seconds.

innaticalOS can't renew it for you. You get an [alert](alerts.md) two weeks before it expires.

## Moving a domain here

A day before you move a site that people already use, lower the time to live on its DNS records, so that the change reaches everyone quickly. Add the domain to the deploy file, then point the records at your entries.

- **With `dns`,** innaticalOS gets the certificate before you switch. Wait until **Traffic** shows it, then delete the old record. The new one is there within a minute.
- **Without it,** the certificate can only be made once the domain points here. That usually takes a minute or two, and until then the site can't be opened over HTTPS. Pick a quiet moment.

## HTTP/2 and gRPC

Browsers use HTTP/2 with an entry by themselves. Services don't have to do anything for that, because the entry talks HTTP/1.1 to them.

A gRPC service needs HTTP/2 the whole way, so say so in the deploy file:

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
port = 50051
protocol = "h2c"
domains = ["api.example.com"]
```

The entry takes care of encryption, so the service should answer without TLS. This needs an entry with open ports, because gRPC doesn't work through a tunnel. HTTP health checks use HTTP/1.1, so give a service like this a [command](deploy-file.md#health-checks) instead.

## Other ports

Game servers, mail and anything else that doesn't speak HTTP can have ports of their own:

```toml
[services.game]
image = "ghcr.io/acme/game:1.4"
background = true
public = ["25565", "19132/udp", "2222:22"]
```

Every entry with open ports listens on them and passes visitors on to the service's copies. `"2222:22"` opens port 2222 and sends it to port 22 of the service. Ports are TCP unless they end in `/udp`.

Each port belongs to one service in the whole cluster, and the ports the server uses itself can't be given away. If another program already has a port, you get an [alert](alerts.md).

- If your provider or router has a firewall, open the port there too.
- The entry passes on what it gets without adding encryption, so the service has to bring its own.
- The service sees connections coming from the cluster, not from the visitor's own address, unless it [asks to be told](visitors.md#other-ports).
- A UDP visitor stays with one copy until it's been quiet for two minutes.

These need an entry with open ports. They don't work through a tunnel.

## Without opening ports

If you can't forward ports, or you'd rather not show your address, Cloudflare Tunnel does the same job over an outgoing connection.

You can make one tunnel for the whole cluster under **Traffic** by pasting its token. You then add each domain in Cloudflare yourself.

Or a service can bring its own, and innaticalOS does the work in Cloudflare for you:

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
port = 3000
domains = ["api.example.com"]
tunnel = "${CLOUDFLARE_TOKEN}"
```

`tunnel` names a [secret](secrets.md) that holds a Cloudflare API token. Don't list it in the service's own `secrets`, because the service doesn't need to see it. The token needs two permissions, which are Cloudflare Tunnel Edit on the account and DNS Edit on just the zones you use. Services in the same project share a tunnel, so they should all name the same secret.

innaticalOS makes the tunnel and a DNS record for each domain, and removes them when you remove the domain. It never touches a record it didn't make. If the domain already has one, delete it in Cloudflare and the tunnel takes over within a minute.

You still need an entry, because that's where the tunnel's connector runs, but it doesn't have to have any ports open. A domain has either `tunnel` or `dns`, not both.
