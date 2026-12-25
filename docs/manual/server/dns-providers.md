# Writing a DNS provider

innaticalOS can [look after DNS](domains.md#letting-innaticalos-look-after-dns) at Cloudflare, DigitalOcean, Route 53, Google Cloud and Azure. For anywhere else, you can write a provider. It's a small web service that answers three requests, and you can write it in any language.

## Adding it

Run the provider as a service, and name it in `dns`:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
domains = ["example.com"]
dns = { service = "acme-dns", key = "${ACME_DNS_TOKEN}" }

[services.acme-dns]
image = "ghcr.io/acme/dns:1"
port = 8080
background = true
reached_by = []
```

`key` names a secret of the service with the domain. innaticalOS sends it with every request as `Authorization: Bearer`, so check it.

In the cluster's own deploy file, you can use `url = "https://dns.example.com"` in place of `service` if the provider runs somewhere else.

## The requests

Everything is JSON. Names are whole and have no dot at the end, like `shop.example.com` or `*.example.com`. Types are `A`, `AAAA`, `CNAME` and `TXT`.

| Request | What it does |
| --- | --- |
| `GET /zones` | Lists the zones that it can change, as `{"zones": ["example.com"]}` |
| `GET /records?name=…&type=…` | Lists the values of a record, as `{"values": ["203.0.113.7"]}`. The list is empty if there's no such record |
| `PUT /records` | Gets `name`, `type`, `values` and `ttl`, and makes those the record's only values. An empty list deletes it |

Answer any other request with a status of 400 or higher, and put what went wrong in `{"error": "…"}`. People see that text in **Traffic**.

innaticalOS adds a `TXT` record like `_innos.shop.example.com` next to the ones it makes, so that it never changes anyone else's. It also uses `TXT` records to prove that a domain is yours when it gets a certificate, and waits a minute for them to spread.
