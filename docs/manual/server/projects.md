# Projects and GitHub Actions

One deploy file is fine until several repositories want to change it. A **project** is a deploy file of its own that lives next to the code it deploys. The cluster adds it to the others, and nobody has to touch the main file to add a service.

## Deploying from GitHub Actions

Tell the cluster which GitHub accounts it trusts, in its main file:

```toml
[deploy.github]
owners = { acme = 1234567 }
```

The number is the account's ID, which you can get with `gh api users/acme --jq .id`. It's there because names can change hands. If someone takes over an old name, their ID won't match.

Any repository that account owns can now deploy the project with its own name, so `acme/shop` deploys `shop`. There's no token to store, because GitHub vouches for the workflow.

The first repository to deploy a project owns it from then on. If you trust two accounts and both have a repository called `shop`, the second one is refused.

![You push to main, GitHub sends the file, the cluster checks who sent it, and the new version is deployed](../images/project.webp)

```yaml
permissions:
  contents: read
  id-token: write
steps:
  - uses: actions/checkout@v4
  - uses: innatical/os/actions/deploy@main
    with:
      server: https://acme.example.ts.net
```

The action sends `innos.toml` and waits for the deploy to finish. If the file lists a secret and the workflow has an environment variable with the same name, it sets the secret too.

It also pins each image to exactly what its tag points at right now. That's why pushing a new `latest` deploys even though the file is the same. Set `pin-images: false` if you don't want that.

Only pushes to `main` count unless you list others in `branches`. If the same account deploys to more than one cluster, give each its own `audience`, so a workflow meant for one can't be used on another.

### Staging and other environments

One file can describe production and any other environments. List only what's different:

```toml
[services.web]
image = "ghcr.io/acme/shop:latest"
port = 3000
copies = 3
domains = ["shop.example.com"]
databases = { main = "shop" }

[environments.staging.services.web]
copies = 1
domains = ["staging.shop.example.com"]
databases = { main = "shop-staging" }
```

Then deploy it with `environment: staging` in the action, or from a terminal:

```sh
inn os deploy apply innos.toml --project shop --environment staging
```

Staging becomes a project of its own called `shop-staging`, with its own vault, tokens and history. Everything in it gets the same ending, so `web` is `web-staging`, and settings like `reached_by` and `databases` follow. Without an environment, the file deploys production and the rest is ignored.

- A setting you list replaces the one above it. Tables like `env` are combined, so you only list the variables that differ.
- Each environment needs its own domains, and its own names in the cluster's databases. A deploy that would share production's is refused. Set `domains = []` if an environment doesn't need any.
- Nothing is renamed inside your containers. If your app opens `api.innos`, put that address in `env` and set `api-staging.innos` for staging.
- A secret from a [named vault](secrets.md), like `shared/API_KEY`, is the same one in every environment unless you list different `secrets`.

By default the same `branches` can deploy every environment. To deploy staging from another branch, say so in the cluster's main file:

```toml
[deploy.github]
owners = { acme = 1234567 }
branches = ["main"]
environments = { staging = ["develop"] }
```

`develop` can now deploy staging and nothing else, and `main` can't deploy staging anymore unless you list it there too.

### Moving or renaming a repository

A repository keeps its project when it moves to another account that the cluster trusts. If you rename it, its name no longer matches the project, and its deploys are refused until you say what should happen. Either change the name back, or let go of the old project:

```sh
inn os deploy forget-repository shop
```

The renamed repository can then deploy a project with its new name. The old project keeps running until you remove it, and its services have to go before the new one can use the same names. The same command hands a project to a different repository.

## Without GitHub

Make a token that can only deploy one project, and use it from any CI:

```sh
inn os tokens create shop-ci --project shop
```

[The command line](command-line.md) explains how to use it there.

To let a person work on one project, give them a [role](people.md#roles) in it.

## What projects share

A project can use the cluster's databases:

```toml
[services.web]
image = "ghcr.io/acme/shop:latest"
port = 3000
databases = { main = "shop" }

[logins.main]
shop-reports = { name = "shop", access = "read", hide = ["sessions"] }
```

It owns the names it uses inside them. Once `shop` uses the `shop` database in `main`, no other project can, even after the project is gone, because its data is still there.

Names of services, databases and jobs are shared too. A project can't replace something that belongs to the main file or to another project.

A domain belongs to one project too, so a project can't take over part of another's site. If two of them should [split one by path](domains.md#splitting-a-domain-by-path), or one uses a wildcard that covers the other's domain, allow it for both in the main file:

```toml
[projects.shop]
shares = ["example.com"]

[projects.blog]
shares = ["example.com"]
```

Only one of them can publish the domain with `dns` or `tunnel`.

Each project has [a vault of its own](secrets.md) for secrets that several of its services need.

## Removing one

```sh
inn os deploy remove-project shop
```
