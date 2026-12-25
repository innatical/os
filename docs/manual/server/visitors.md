# Controlling who gets in

An [entry](domains.md) can turn visitors away, slow them down or ask them to sign in before a service sees them. You set this per service in the deploy file, so the service needs no code for it:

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
| `sign_in` | [Asks people to sign in](#asking-people-to-sign-in) |
| `sticky` | [Keeps each visitor on one copy](#staying-on-one-copy) |
| `headers` | Headers to put on every answer from the service. An empty one is taken off |
| `redirects` | [Sends visitors somewhere else](#redirects) |
| `proxy` | [Tells the service who connects](#other-ports) to its public ports |

Changes take effect within a few seconds and don't restart the service.

These settings are for visitors from outside. Use [`reached_by`](deploy-file.md#reaching-it) to say which of your own services can connect.

## Limits

A visitor who goes over the limit gets the status 429 and is told how long to wait. They can make requests again little by little, not all at once when the minute is over.

Everyone behind the same address shares a limit, such as an office or a school, so leave plenty of room. Each entry counts for itself. With two entries, a visitor who uses both can make up to twice as many requests.

## Asking people to sign in

This is for dashboards, previews and tools that only your own people should open:

```toml
[services.metrics.visitors]
sign_in = true
```

Visitors sign in with their account on this cluster, or with their innatical ID if the cluster is linked to innaticalCloud. With `true`, everyone who has an account gets in. You can also list who does:

```toml
sign_in = { people = ["sam"], roles = ["developer"] }
```

Someone gets in if they're listed, or if they have one of the [roles](people.md) for the whole cluster or for the service's project. Administrators always get in.

The service finds the person's name in the `X-Innos-User` header. Visitors can't set that header themselves. People stay signed in for a week on each domain, and changing their password signs them out. To add a way to sign out, link to `/_innos/sign-out`.

Signing in needs HTTPS. Requests that aren't from a browser get the status 401, so put an API that programs use on its own service or domain.

## Staying on one copy

Each request can go to a different copy of a service. If a copy keeps something about a visitor in its own memory, like a login or an open upload, that doesn't work. With `sticky = true`, a visitor keeps coming back to the copy that answered them first:

```toml
[services.web.visitors]
sticky = true
```

The entry remembers the copy in a cookie that lasts until the browser is closed. When that copy is gone, after an update or because its server went offline, the visitor gets another one and stays there. Whatever the old copy remembered is lost, so it's better to keep logins in a [database](databases.md) if you can.

A service that [sleeps when it's quiet](autoscaling.md#sleeping-when-its-quiet) can't be sticky.

## Redirects

```toml
redirects = { "/old" = "/new", "/docs/*" = "https://docs.example.com/*", "www.example.com" = "https://example.com" }
```

The left side is a path, everything below a path, or one of the service's domains. A `*` on the right keeps the rest of the path, and redirecting a domain always does. What comes after `?` is kept too.

Browsers remember a redirect for up to an hour.

## Other ports

`allow` and `block` also work for the service's [public ports](domains.md#other-ports).

A service behind a public port sees connections coming from the cluster. With `proxy = true`, each TCP connection starts with a PROXY protocol header that says who is really connecting. Only turn it on if the service expects that header. HAProxy, nginx, Postfix and many game proxies can.
