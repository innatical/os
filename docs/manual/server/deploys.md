# Deploying your own services

The store is for other people's software, and Deploy is for yours. You write a file that says what should run, and the cluster keeps it that way:

```toml
[databases.main]
engine = "postgres"

[services.api]
image = "ghcr.io/acme/api:1.4"
port = 3000
domains = ["api.example.com"]
databases = ["main"]
secrets = ["API_KEY"]
copies = 2
```

That's a database and two copies of an API, on a domain with a certificate. [The deploy file](deploy-file.md) covers everything else.

![The Deploy overview, with eight of eight copies running and the last deploy live](../images/server-deploy.webp)

You need [a cluster](clusters.md) first, even if it only has one server. If you know Kubernetes, [this page](moving-from-kubernetes.md) shows what everything is called here.

## Getting the file there

**From git.** Open **Deploy** and choose your repository. The cluster checks the branch every five minutes and deploys each new commit. It can build services from the code too. For a private repository, add the deploy key it shows you or use an access token.

**From your computer.** Upload it in Deploy, or use `inn`. `plan` shows what would change without changing it:

```sh
inn os deploy plan deploy.toml
inn os deploy apply deploy.toml
```

![The deploy file in Deploy, with a button to upload a new version](../images/server-source.webp)

**From GitHub Actions or another repository.** See [Projects](projects.md).

## Looking before you leap

Turn on **Approve each commit** in Deploy's settings, and new commits wait on the Overview page until someone lets them through. Each one lists what it would change.

## What happens during a deploy

| Service | How it's replaced |
| --- | --- |
| Without volumes | The new copy starts next to the old one. Once it's healthy, the old one gets no new visitors, has two seconds to finish, and is asked to stop. Visitors don't notice |
| With volumes | The old copy stops first, because two copies writing to the same files would damage them |

If the new copy never becomes healthy, Deploy tells you what went wrong. A service without volumes keeps its old copy running.

**Add a [health check](deploy-file.md#health-checks) to anything you care about.** Without one, a service counts as healthy as soon as it starts.

Services update side by side, so a slow one doesn't hold up the others. A service that uses a database waits for that database.

### Trying a version on some visitors first

A service with a domain can give a new version to a few visitors before everyone gets it:

```toml
[services.web]
image = "acme/web:2.4"
port = 3000
domains = ["example.com"]
rollout = { steps = [5, 25, 50], wait = "10m" }
```

The new version starts next to the old one as `web-next` and gets 5% of visitors. It gets 25% after 10 minutes, then 50%, and then it replaces the old one. `rollout = {}` uses 10% and 50%, 5 minutes apart.

**It's taken back by itself**, with an [alert](alerts.md), if its copies fail their checks or it clearly gives more server errors than the old version. That comparison needs at least 20 requests a minute. You can also finish or undo the rollout yourself on the service's page in Deploy.

- The first deploy with `rollout` goes out as usual, because there's nothing to compare it with.
- Both versions use the same databases, so a [migration](jobs.md) has to work for both. It runs once, before the new version starts.
- Your other services, and visitors on [other ports](domains.md#other-ports), use the old version until it's replaced.
- Visitors are told apart by IP address, and each one stays on the version they got.
- It needs room for the extra copies, and doesn't work with volumes, numbered copies or GPUs.

## Going back

Open the project, choose an earlier deploy and press **Roll back to this**. If the newest deploy failed, the button to go back is at the top of the project. New commits then wait until you deploy one, so the bad one doesn't come straight back.

![The list of deploys, with the newest one marked as live](../images/server-deploys.webp)

**A rollback doesn't change your database.** If a migration did the damage, [take the database back](backups.md#restoring) as well.

## Stopping

**Stop deploying** leaves everything running, but the cluster no longer moves or restores those services when a server goes offline.
