# Cloud access without keys

A service can use AWS, Google Cloud or Azure without a saved key. Your cluster gives it a token that says who it is and works for an hour, and the cloud swaps that for the access you allow.

## Give the cluster an address

The cloud needs somewhere to check the tokens. Pick a domain that no service uses, [point it at your entries](domains.md), and add it to the cluster's file:

```toml
[identity]
domain = "id.example.com"
```

innaticalOS answers there with its public key, so nothing secret is at that address.

Choose a domain you'll keep. If it changes, you have to set up every cloud again.

## Who a service is

Use this name when you tell the cloud who gets in:

| Where the service is | Its name |
| --- | --- |
| `web` in the project `shop` | `project:shop:web` |
| `web` in the cluster's own file | `cluster:web` |

**Always check the whole name in the cloud's rules.** If you only check that the token came from your cluster, every service gets in.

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

The clouds' own libraries find the tokens by themselves. If your program reads them itself, they're in `/run/innos/identity`. Read the file again each time, because it's replaced before it runs out.

[Jobs](jobs.md) can use `identity` too. A job that starts `from` a service gets that service's settings, but its tokens carry the job's own name.

## Anything else that takes OpenID Connect

Set `audience` to who the token is for:

```toml
identity = { audience = "https://vault.example.com" }
```

The token is in the file that `INNOS_IDENTITY_TOKEN_FILE` names. Whoever receives it checks it with the keys at your domain, and has to check the audience and the name too.
