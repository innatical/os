# Domains and public sites

To put a service on the internet, you need a domain and an **entry**. An entry is a server that visitors arrive at. It passes them on to healthy copies of the service, and gets and renews the certificates.

![A visitor reaches an entry, which passes the request to a healthy copy of the service](../images/domains.webp)

## Setting up an entry

1. Open **Deploy**, then **Traffic**, and turn on a server. It starts listening on ports 80 and 443.
2. If it's behind a router, forward both ports to it.
3. Point your domain at its public address with an A record, and an AAAA record if it has IPv6. On Cloudflare, innaticalOS can [make these for you](#letting-innaticalos-look-after-dns).

![Traffic in Deploy, with nova turned on as an entry that listens on ports 80 and 443](../images/server-traffic.webp)

**Use two entries if you can**, and list both addresses in DNS. Visitors then still get through when one is offline.

An entry can run other services too. Turn on **Entry only** if you'd rather it didn't. A [witness](clusters.md#how-many-servers) can also be an entry.

If you can't open ports, [use a tunnel](#without-opening-ports).

An entry only answers for domains that a service has. If someone opens its IP address or another domain that points at it, it closes the connection without an answer. An uptime check has to use one of your domains too.

## Giving a service its domain

In the deploy file:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
domains = ["example.com", "www.example.com"]
```

For a service from the store, add the domain on its page in **Apps**, or run `inn os services domain wiki wiki.example.com`.

You can also [limit, block or redirect visitors, or ask them to sign in](visitors.md).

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

Here `api` gets `example.com/api` and everything below it, and `web` gets the rest.

- The longest path that matches wins. `/apis` isn't below `/api`, so it goes to `web`.
- The service sees the full path, so `api` is asked for `/api/users` and not `/users`.
- Requests with `.` or `..` in the path are refused. Browsers never send those.
- Two [projects](projects.md#what-projects-share) can only share a domain if the main file allows it.

## Wildcards

`*.example.com` covers every name one level below `example.com`, like `acme.example.com`. It doesn't cover `example.com` itself or `a.b.example.com`. A service with the exact name goes first.

```toml
[services.tenants]
image = "ghcr.io/acme/tenants:1.4"
port = 3000
domains = ["*.example.com"]
dns = "${CLOUDFLARE_TOKEN}"
```

A wildcard needs `dns` to get its certificate. Without it, use [your own certificate](#using-your-own-certificate) or a tunnel.

## Letting innaticalOS look after DNS

If your domain is on Cloudflare, `dns` keeps its records for you:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
domains = ["example.com", "www.example.com"]
dns = "${CLOUDFLARE_TOKEN}"
```

It names a [secret](secrets.md) with a Cloudflare API token that has DNS Edit on just the zones you use. Don't list it in the service's own `secrets`. Services in the same project should all name the same one.

Every domain then points at all of your entries with open ports, and follows when they change. An entry that's offline for 10 minutes is taken out until it's back, unless it's the last one.

- **innaticalOS never touches a record it didn't make.** If a domain already has one, **Traffic** says so. Delete it, and a new one is made within a minute.
- Make the records yourself if your provider sends outgoing traffic from a different address than visitors use, because innaticalOS would find the wrong one.

### Other DNS providers

Say where your domain is:

```toml
dns = { provider = "route53", key = "${DNS_KEY}" }
```

| `provider` | What the secret holds |
| --- | --- |
| `digitalocean` | An API token that can read and change domains |
| `route53` | An AWS access key, as its ID and its secret with a colon between them. It needs `route53:ListHostedZones`, `route53:ListResourceRecordSets` and `route53:ChangeResourceRecordSets` |
| `google` | The key file of a Google Cloud service account with the DNS Administrator role |
| `azure` | What `az ad sp create-for-rbac --json-auth` prints, for a service principal with the DNS Zone Contributor role |

With these, you'll also see `TXT` records like `_innos.example.com`, which mark the records that innaticalOS made.

For any other place, you can [write a provider](dns-providers.md).

## Using your own certificate

Entries get certificates by themselves. To use one from your company or another authority, name a [secret](secrets.md) that holds it:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
domains = ["example.com"]
certificate = "${WEB_CERTIFICATE}"
```

Put the certificate, any certificates between it and its authority, and the private key in the secret, one after the other as PEM. It has to cover all of the service's domains.

**You have to renew it yourself.** You get an [alert](alerts.md) two weeks before it expires. Change the secret, and entries use the new one within seconds.

## Moving a domain here

1. A day before, lower the time to live on the domain's DNS records, so the change reaches everyone quickly.
2. Add the domain to the deploy file.
3. Switch the records:
   - **With `dns`,** wait until **Traffic** shows the certificate, then delete the old record. The new one is there within a minute.
   - **Without it,** point the records at your entries. The site can't be opened over HTTPS for a minute or two while the certificate is made, so pick a quiet moment.

## HTTP/2 and gRPC

Browsers use HTTP/2 with an entry by themselves, and your service doesn't have to do anything for that.

A gRPC service needs HTTP/2 the whole way, so set `protocol`:

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
port = 50051
protocol = "h2c"
domains = ["api.example.com"]
```

- The service should answer without TLS, because the entry takes care of encryption.
- It needs an entry with open ports, because gRPC doesn't work through a tunnel.
- Use a [command](deploy-file.md#health-checks) for its health check, because HTTP checks use HTTP/1.1.

## Services with their own encryption

Some services need to do the encryption themselves, like a mail server, or one that asks visitors for a certificate. With `protocol = "tls"`, the entry reads which domain a visitor wants and passes the connection on without opening it:

```toml
[services.vault]
image = "ghcr.io/acme/vault:1.4"
port = 8443
protocol = "tls"
domains = ["vault.example.com", "*.tenants.example.com"]
```

- The service brings its own certificate and renews it. innaticalOS doesn't make one.
- A wildcard also covers deeper names here, like `a.b.tenants.example.com`.
- Visitors on port 80 are sent to HTTPS.
- The service gets whole domains, not paths. The entry can't see requests, so of the [visitor settings](visitors.md) only `allow`, `block` and `proxy` work.
- It needs an entry with open ports.

## Other ports

Game servers, mail and anything else that doesn't speak HTTP can have ports of their own:

```toml
[services.game]
image = "ghcr.io/acme/game:1.4"
background = true
public = ["25565", "19132/udp", "2222:22"]
```

Every entry with open ports listens on them. `"2222:22"` opens port 2222 and sends it to port 22 of the service. Ports are TCP unless they end in `/udp`.

- If your provider or router has a firewall, open the port there too.
- **The entry doesn't add encryption**, so the service has to bring its own.
- The service sees connections coming from the cluster, unless it [asks for the visitor's address](visitors.md#other-ports).
- A UDP visitor stays with one copy until it's been quiet for two minutes.
- Each port belongs to one service in the whole cluster. If another program already has it, you get an [alert](alerts.md).
- These don't work through a tunnel.

## Without opening ports

Cloudflare Tunnel works over an outgoing connection, so you don't open ports or show your address. You still need an entry, but it doesn't need any open ports.

You can make one tunnel for the whole cluster by pasting its token under **Traffic**. You then add each domain in Cloudflare yourself.

Or let innaticalOS do the work in Cloudflare for a service:

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
port = 3000
domains = ["api.example.com"]
tunnel = "${CLOUDFLARE_TOKEN}"
```

`tunnel` names a [secret](secrets.md) with a Cloudflare API token. Give the token two permissions:

- Cloudflare Tunnel Edit on the account
- DNS Edit on just the zones you use.

innaticalOS makes the tunnel and the DNS records, and removes them when you remove the domain.

- Don't list the token in the service's own `secrets`. Services in the same project should all name the same one.
- If a domain already has a record, delete it in Cloudflare and the tunnel takes over within a minute.
- A domain has either `tunnel` or `dns`, not both.
