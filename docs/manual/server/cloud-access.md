# Cloud access without keys

A service that uses AWS, Google Cloud or Azure doesn't need a key saved anywhere. Your cluster can vouch for it instead. The service gets a token that says who it is and only works for an hour, and the cloud swaps it for access to the things you allow.

## Give the cluster an address

The cloud needs somewhere to check the tokens. Pick a domain that no service uses, [point it at your entries](domains.md), and add it to the cluster's file:

```toml
[identity]
domain = "id.example.com"
```

innaticalOS gets a certificate for it and answers there with the public half of its key. There's nothing secret at that address. The cluster makes a new key every 90 days, and clouds pick it up by themselves.

Choose a domain you'll keep. If it changes, every cloud has to be set up again.

## Who a service is

Every token names one service. You use that name when you tell the cloud who gets in:

| Where the service is | Its name |
| --- | --- |
| `web` in the project `shop` | `project:shop:web` |
| `web` in the cluster's own file | `cluster:web` |

A project can't pretend to be another one, because innaticalOS writes the name. Check the whole name in the cloud's rules, and not only that the token came from your cluster.

## AWS

1. In IAM, add an identity provider of the type OpenID Connect. The provider URL is `https://id.example.com` and the audience is `sts.amazonaws.com`.
2. Make a role that trusts it. In the trust policy, require that `id.example.com:sub` equals `project:shop:web`.
3. Name the role in the deploy file:

```toml
[services.web]
image = "ghcr.io/acme/web:3"
port = 3000
identity = { aws = "arn:aws:iam::123456789012:role/web" }
```

## Google Cloud

1. Make a workload identity pool with an OpenID Connect provider. The issuer is `https://id.example.com`. Map `google.subject` to `assertion.sub`, and leave the audience on its default.
2. Let the subject `project:shop:web` use a service account, or give it access to what it needs directly.
3. Name the provider in the deploy file, and the service account if you use one:

```toml
[services.web.identity.google]
provider = "projects/123456/locations/global/workloadIdentityPools/innos/providers/innos"
account = "web@acme.iam.gserviceaccount.com"
```

## Azure

1. Open the app registration or managed identity, and add a federated credential of the type "Other issuer". The issuer is `https://id.example.com` and the subject is `project:shop:web`.
2. Copy both IDs into the deploy file:

```toml
[services.web.identity.azure]
tenant = "11111111-2222-3333-4444-555555555555"
client = "66666666-7777-8888-9999-000000000000"
```

## In your program

The clouds' own libraries find all of this by themselves, so there's nothing to change if you use one. The tokens are files in `/run/innos/identity`, and innaticalOS replaces them long before they run out. A program that reads them itself should read the file again each time.

[Jobs](jobs.md) can use `identity` too. A job that starts `from` a service gets that service's settings, but its tokens carry the job's own name.

## Anything else that takes OpenID Connect

Set `audience` to who the token is for:

```toml
identity = { audience = "https://vault.example.com" }
```

The token is in the file that `INNOS_IDENTITY_TOKEN_FILE` names. Whoever receives it can check it with the keys at your domain, as long as they also check the audience and the name.
