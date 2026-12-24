# Domains and public sites

To put a service on the internet at an address of your own, you need two things. The first is a domain. The second is an **entry**, which is a server that visitors arrive at. It passes them on to healthy copies of the service, wherever those are running, and gets and renews the certificates.

![A visitor reaches an entry, which passes the request to a healthy copy of the service](../images/domains.webp)

## Setting up an entry

Open **Deploy**, then **Traffic**, and turn on a server you want visitors to arrive at. It starts listening on ports 80 and 443. Point your domain at that server's public address with an A record, and forward both ports to it if it's behind a router. If the server has a public IPv6 address too, add it with an AAAA record.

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

You still need an entry, because that's where the tunnel's connector runs, but it doesn't have to have any ports open.
