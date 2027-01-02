# Projects and GitHub Actions

A **project** is a deploy file of its own that lives next to the code it deploys. The cluster adds it to the others, so nobody has to touch the main file to add a service.

## Deploying from GitHub Actions

![You push to main, GitHub sends the file, the cluster checks who sent it, and the new version is deployed](../images/project.webp)

1. Tell the cluster which GitHub accounts it trusts, in its main file. The number is the account's ID, which you get with `gh api users/acme --jq .id`.

   ```toml
   [deploy.github]
   owners = { acme = 1234567 }
   ```

2. Add this to the repository's workflow:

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

Every repository in that account can now deploy the project with its own name, so `acme/shop` deploys `shop`. There's no token to store, because GitHub vouches for the workflow.

The action sends `innos.toml` and waits for the deploy to finish. In **Deploy**, it's listed by its commit message, with who wrote it and a link to the commit. A pull request's preview is listed by the pull request's title.

- **Secrets** that the file lists are set too, if the workflow has an environment variable with the same name.
- **Images** are pinned to what their tag points at right now, so a new `latest` deploys even if the file is the same. Set `pin-images: false` to turn that off.
- **Branches** other than `main` only count if you list them in `branches`.
- **Several clusters** should each have their own `audience`, so a workflow meant for one can't be used on another.

The first repository to deploy a project owns it. If another account you trust has a repository with the same name, it's refused.

### Staging and other environments

One file can describe production and other environments. List only what's different:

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

Deploy it with `environment: staging` in the action, or from a terminal. Without an environment, you deploy production.

```sh
inn os deploy apply innos.toml --project shop --environment staging
```

Staging becomes a project of its own called `shop-staging`, with its own vault, tokens and history.

- A setting you list replaces the one above it. Tables like `env` are combined, so list only the variables that differ.
- **Each environment needs its own domains and database names.** A deploy that would share production's is refused. Use `domains = []` for none.
- Names stay the same inside an environment, so in staging `api.innos` is staging's `api`.
- A secret from a [named vault](secrets.md#secrets-for-services), like `shared/API_KEY`, is shared by every environment unless you list different `secrets`.

The same `branches` can deploy every environment. To use another branch for staging, say so in the cluster's main file:

```toml
[deploy.github]
owners = { acme = 1234567 }
branches = ["main"]
environments = { staging = ["develop"] }
```

`develop` can now only deploy staging, and `main` can't deploy staging anymore unless you list it there too.

### A preview for each pull request

The cluster can run a copy of your project for every open pull request, so people can try a change before it's merged.

1. Say which projects may have previews, in the cluster's main file. Then point `*.preview.example.com` at your entries.

   ```toml
   [previews]
   projects = ["shop"]
   domain = "preview.example.com"
   ```

2. Add this to the project's file, with anything that should differ from production. `{number}` is the pull request's number.

   ```toml
   [environments.preview]
   each = "pull_request"

   [environments.preview.services.web]
   env = { BANNER = "Preview of #{number}" }
   ```

3. Run the action for pull requests, including when they close:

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

Pull request 42 becomes the project `shop-preview-42`, at `shop-42.preview.example.com`. The action's `url` output has that address.

**A preview is deleted with all its data** when the pull request closes, or after 7 days without a new version. Until then:

- It runs one copy of everything unless you list `copies`, and makes way when the cluster is full.
- Its databases and volumes start empty, aren't backed up, and are on the server's own disk.
- It leaves out `public`, `dns`, `tunnel` and `certificate`.

Anyone who can open a pull request in the repository decides what its preview runs. So a preview can't use other domains, the shared vault or the cluster's databases, and pull requests from forks can't deploy at all. **It can still reach production's services inside the cluster**, so set [`reached_by`](deploy-file.md#reaching-it) on the ones it shouldn't.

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

### Moving or renaming a repository

If you move a repository to another account the cluster trusts, it keeps its project.

If you rename it, its deploys are refused, because the name no longer matches. Change the name back, or let go of the old project:

```sh
inn os deploy forget-repository shop
```

The renamed repository can then deploy a project with its new name. The old project keeps running, along with its domains and databases, until you remove it. The same command hands a project to a different repository.

## Without GitHub

Make a token that can only deploy one project, and use it [from any CI](command-line.md#in-scripts-and-ci):

```sh
inn os tokens create shop-ci --project shop
```

To let a person work on one project, give them a [role](people.md#roles) in it. A project's services can use [the cluster API](api.md#in-a-project) once the cluster's main file lets them.

## Names

Every project has its own names, so `shop` and `blog` can both have an `api`. Inside a project, `api.innos` is its own `api`, or the main file's if it doesn't have one.

To use a service from another project, write the project first:

| Where | What to write |
| --- | --- |
| In a deploy file, like `reached_by` or `databases` | `blog/api` |
| In your app | `api.blog.innos` |
| In a terminal | `inn os logs blog/api` |

Containers, backups and messages about the whole cluster call it `blog-api`, and nothing else can use that name.

Older projects, from before each had its own names, keep the ones they have. Those still have to be different from everyone else's, and their environments keep an ending, like `api-staging`.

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

A domain belongs to one project too. To [split one by path](domains.md#splitting-a-domain-by-path), or use a wildcard that covers another project's domain, allow it for both in the main file:

```toml
[projects.shop]
shares = ["example.com"]

[projects.blog]
shares = ["example.com"]
```

Only one of them can publish the domain with `dns` or `tunnel`.

## Limiting a project

To keep one project from filling the cluster, say in the main file how much it may use. Leave out what doesn't matter.

```toml
[projects.shop]
most = { memory = "8g", cpus = 4, copies = 20, disk = "100g", gpus = 1 }
```

A deploy that needs more is refused, and says by how much. The cluster counts the most that the project could use:

- `memory` and `cpus` are added up over every copy. If you limit one, everything in the project has to set it.
- A service that grows counts with its highest number of copies, and a job with as many runs as may go at once.
- `disk` counts [cloud disks](deploy-file.md#cloud-disks).
- The extra copies during an update don't count.

Each [environment](#staging-and-other-environments) is a project of its own, with its own limits.

## Removing one

```sh
inn os deploy remove-project shop
```
