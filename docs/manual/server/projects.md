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

Staging becomes a project of its own called `shop-staging`, with its own vault, tokens and history. Without an environment, the file deploys production and the rest is ignored.

- A setting you list replaces the one above it. Tables like `env` are combined, so you only list the variables that differ.
- Each environment needs its own domains, and its own names in the cluster's databases. A deploy that would share production's is refused. Set `domains = []` if an environment doesn't need any.
- Your app doesn't need to know which environment it's in to find its other services. In staging, `api.innos` is staging's `api`.
- A secret from a [named vault](secrets.md), like `shared/API_KEY`, is the same one in every environment unless you list different `secrets`.

By default the same `branches` can deploy every environment. To deploy staging from another branch, say so in the cluster's main file:

```toml
[deploy.github]
owners = { acme = 1234567 }
branches = ["main"]
environments = { staging = ["develop"] }
```

`develop` can now deploy staging and nothing else, and `main` can't deploy staging anymore unless you list it there too.

### A preview for each pull request

The cluster can run a copy of your project for every open pull request, so people can try a change before it's merged. First say in the cluster's main file which projects may have them:

```toml
[previews]
projects = ["shop"]
domain = "preview.example.com"
```

Point `*.preview.example.com` at your entries, so that each preview's address works right away. Then add this to the project's file, with anything that should differ from production:

```toml
[environments.preview]
each = "pull_request"

[environments.preview.services.web]
env = { BANNER = "Preview of #{number}" }
```

And run the action for pull requests, including when they close:

```yaml
on:
  pull_request:
    types: [opened, synchronize, reopened, closed]
permissions:
  contents: read
  id-token: write
jobs:
  preview:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: innatical/os/actions/deploy@main
        with:
          server: https://acme.example.ts.net
          environment: preview
```

Pull request 42 becomes the project `shop-preview-42`, and `shop.example.com` becomes `shop-42.preview.example.com`. The action's `url` output has that address. In `[environments.preview]`, `{number}` is the pull request's number.

A preview starts small and stays out of production's way:

- Everything runs as one copy unless you list `copies`, and it makes way when the cluster is full.
- Its databases and volumes start empty, aren't backed up, and are on the server's own disk.
- It leaves out `public`, `dns`, `tunnel` and `certificate`.

When the pull request closes, the preview is deleted with all its data. The same happens after 7 days without a new version.

Anyone who can open a pull request in the repository decides what its preview runs. That's why a preview can't deploy anything else, use other domains, read the shared vault or use the cluster's databases. GitHub doesn't let pull requests from forks deploy at all.

Secrets that every preview needs go in a vault of their own:

```sh
inn os secrets set STRIPE_TEST_KEY --project shop-preview
```

You can change the rules under `[previews]`:

| Setting | What it does |
| --- | --- |
| `idle` | How long a preview stays without a new version, like `"3d"` |
| `count` | How many there can be at once. It's 20 unless you change it |
| `most` | [The most](#limiting-a-project) that each one may use |
| `databases` | The cluster's databases that previews may use, like `["main"]`. Data they leave there isn't deleted |
| `secrets` | Secrets from named vaults that they may read, like `["shared/NPM_TOKEN"]` |

Previews can still reach production's services inside the cluster. Set [`reached_by`](deploy-file.md#reaching-it) on the ones they shouldn't.

### Moving or renaming a repository

A repository keeps its project when it moves to another account that the cluster trusts. If you rename it, its name no longer matches the project, and its deploys are refused until you say what should happen. Either change the name back, or let go of the old project:

```sh
inn os deploy forget-repository shop
```

The renamed repository can then deploy a project with its new name. The old project keeps running until you remove it, and the new one can't use its domains or databases until then. The same command hands a project to a different repository.

## Without GitHub

Make a token that can only deploy one project, and use it from any CI:

```sh
inn os tokens create shop-ci --project shop
```

[The command line](command-line.md) explains how to use it there.

To let a person work on one project, give them a [role](people.md#roles) in it.

A project's services can use [the cluster API](api.md#in-a-project) for their own project once the cluster's main file lets them.

## Names

Every project has its own names, so `shop` and `blog` can both have an `api`. Inside a project, `api.innos` is always its own `api`. If it doesn't have one, it's the main file's.

To use a service from another project, write the project first:

| Where | What to write |
| --- | --- |
| In a deploy file, like `reached_by` or `databases` | `blog/api` |
| In your app | `api.blog.innos` |
| In a terminal | `inn os logs blog/api` |

The cluster calls it `blog-api`. That's the name on its containers and backups, and in messages about the whole cluster. Nothing else can use that name.

Projects from before innaticalOS had this keep the names they have, because their data is stored under them. Their names still have to be different from everyone else's, and their environments from that time keep an ending instead, like `api-staging`.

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

A domain belongs to one project, so a project can't take over part of another's site. If two of them should [split one by path](domains.md#splitting-a-domain-by-path), or one uses a wildcard that covers the other's domain, allow it for both in the main file:

```toml
[projects.shop]
shares = ["example.com"]

[projects.blog]
shares = ["example.com"]
```

Only one of them can publish the domain with `dns` or `tunnel`.

Each project has [a vault of its own](secrets.md) for secrets that several of its services need.

## Limiting a project

To keep one project from filling the cluster, say in the main file how much it may use:

```toml
[projects.shop]
most = { memory = "8g", cpus = 4, copies = 20, disk = "100g", gpus = 1 }
```

You can leave out the ones that don't matter. A deploy that needs more is refused, and says by how much.

What counts is the most that the project could use, which is the `memory` and `cpus` of every copy added up. A service that grows counts with its highest number of copies, and a job with as many runs as may go at once. So with a limit on memory, everything in the project has to set `memory`, and the same goes for `cpus`. `disk` counts [cloud disks](deploy-file.md#cloud-disks). The extra copies during an update don't count.

Each [environment](#staging-and-other-environments) is a project of its own, so it has limits of its own too.

## Removing one

```sh
inn os deploy remove-project shop
```
