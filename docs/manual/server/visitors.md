# Controlling who gets in

An [entry](domains.md) can turn visitors away, slow them down or ask them to sign in before they reach a service. You set this in the deploy file, and the service needs no code for it:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
domains = ["example.com", "www.example.com"]

[services.web.visitors]
limit = "300/m"
block = ["203.0.113.0/24"]
headers = { X-Frame-Options = "DENY", Server = "" }
redirects = { "www.example.com" = "https://example.com" }
```

| Setting | What it does |
| --- | --- |
| `limit` | How many requests one visitor may make, like `"20/s"`, `"300/m"` or `"5000/h"` |
| `allow` | The only addresses that get in, like `"203.0.113.7"` or `"10.0.0.0/8"` |
| `block` | Addresses that never get in, even if `allow` has them |
| `cloudflare` | [Only lets in what comes through Cloudflare](#only-through-cloudflare) |
| `sign_in` | [Asks people to sign in](#asking-people-to-sign-in) |
| `sticky` | [Keeps each visitor on one copy](#staying-on-one-copy) |
| `headers` | Headers to put on every answer from the service. An empty one is taken off |
| `redirects` | [Sends visitors somewhere else](#redirects) |
| `proxy` | [Tells the service who connects](#other-ports) when it isn't over HTTP |

Changes take effect within a few seconds and don't restart the service.

These are for visitors from outside. For your own services, use [`reached_by`](deploy-file.md#reaching-it).

## Limits

A visitor who goes over the limit gets the status 429 and is told how long to wait.

- **Leave plenty of room**, because everyone in an office or a school can share one address.
- Each entry counts for itself, so with two entries a visitor can make up to twice as many requests.

## Only through Cloudflare

If a domain uses Cloudflare's proxy or a [tunnel](domains.md#without-opening-ports), someone who finds the entry's address can still go around Cloudflare and whatever it blocks. This closes that way in:

```toml
[services.web.visitors]
cloudflare = true
```

Requests for the service's domains then have to come from Cloudflare's addresses or through a tunnel. The entry closes every other connection without an answer.

- **Turn on the proxy in Cloudflare first**, or nobody gets in.
- Certificates still renew, because certificate checks are always answered.
- It doesn't cover the service's [public ports](domains.md#other-ports).
- Anyone can send requests through a Cloudflare account of their own, so this doesn't replace signing in.

## Asking people to sign in

Use this for dashboards, previews and tools that only your own people should open:

```toml
[services.metrics.visitors]
sign_in = true
```

People sign in with their account on this cluster, or with their innaticalID if it's linked to innaticalCloud. `true` lets in everyone who has an account. You can also list who gets in:

```toml
sign_in = { people = ["sam"], roles = ["developer"] }
```

[Roles](people.md#roles) count for the whole cluster or for the service's project. Administrators always get in.

- The service finds the person's name in the `X-Innos-User` header, which visitors can't set themselves.
- People stay signed in for a week on each domain. Changing their password signs them out.
- To let people sign out, link to `/_innos/sign-out`.
- It needs HTTPS.
- **Programs can't sign in** and get the status 401, so put an API on its own service or domain.

## Staying on one copy

Each request can go to a different copy. That's a problem if a copy keeps something in its own memory, like a login or an open upload. With `sticky = true`, a visitor keeps coming back to the same copy:

```toml
[services.web.visitors]
sticky = true
```

A cookie remembers the copy until the browser is closed. When that copy is gone, like after an update, the visitor gets another one and **whatever the old copy remembered is lost**. Keep logins in a [database](databases.md) if you can.

A service that [sleeps when it's quiet](autoscaling.md#sleeping-when-its-quiet) can't be sticky.

## Redirects

```toml
redirects = { "/old" = "/new", "/docs/*" = "https://docs.example.com/*", "www.example.com" = "https://example.com" }
```

The left side is a path, everything below a path, or one of the service's domains.

- A `*` on the right keeps the rest of the path. Redirecting a domain always does.
- What comes after `?` is kept too.
- Browsers remember a redirect for up to an hour.

## Other ports

`allow` and `block` also work for the service's [public ports](domains.md#other-ports).

On those ports, the service sees connections coming from the cluster. The same goes for a service that [does its own encryption](domains.md#services-with-their-own-encryption). With `proxy = true`, each connection starts with a PROXY protocol header, version 2, that says who is really connecting. On UDP ports, every datagram does.

Only turn it on if the service expects that header, like HAProxy, nginx and Postfix can. Also set `reached_by = []` if no other service needs it, because anything that can connect to it directly could claim to be someone else.
