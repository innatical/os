# Deploying your own services

The store is for other people's software. Deploy is for yours. You write a file that says what should be running, and the cluster makes it so and keeps it that way.

Here's a whole one:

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

That's a database, plus two copies of an API that can reach it, on a domain with a certificate. [The deploy file](deploy-file.md) covers everything else you can put in it.

![The Deploy overview, with eight of eight copies running and the last deploy live](../images/server-deploy.webp)

You need [a cluster](clusters.md) first, even if there's only one server in it. If you're coming from Kubernetes, [this page](moving-from-kubernetes.md) shows what everything is called here.

## Getting the file there

**From git.** Open **Deploy**, choose your repository, and the cluster checks the branch every five minutes and deploys each new commit. Services can be built from the code in the repository too. For a private repository, add the deploy key it shows you, or use an access token.

**From your computer.** Upload it in Deploy, or use `inn`:

```sh
inn os deploy plan deploy.toml
inn os deploy apply deploy.toml
```

`plan` shows what would change without changing it.

![The deploy file in Deploy, with a button to upload a new version](../images/server-source.webp)

**From GitHub Actions or another repository.** See [Projects](projects.md).

## Looking before you leap

If every commit going live by itself makes you nervous, turn on **Approve each commit** in Deploy's settings. New commits then wait on the Deploys page with a list of what they'd change until someone lets them through.

## What happens during a deploy

A service without volumes gets its new copy started next to the old one. The old one only stops once the new one is healthy, so visitors don't notice. If the new copy never becomes healthy, the old one stays, and Deploy tells you what went wrong.

That's only as good as your health check. A service without one counts as healthy when it starts, so [add a check](deploy-file.md) to anything you care about.

Services roll out side by side, a few at a time on each server, so one that's slow or broken doesn't hold up the others. A service that uses one of your databases waits until that database is ready.

A service with volumes stops before the new copy starts, because two copies writing to the same files would damage them.

### Trying a version on some visitors first

For a service with a domain, you can let a new version prove itself on a few visitors before everyone gets it:

```toml
[services.web]
image = "acme/web:2.4"
port = 3000
domains = ["example.com"]
rollout = { steps = [5, 25, 50], wait = "10m" }
```

The new version starts beside the one that's running, as `web-next`, and gets 5% of visitors. After 10 minutes it gets 25%, then 50%, and then it replaces the old one. A visitor who got the new version stays on it. `rollout = {}` goes through 10% and 50%, 5 minutes apart.

It's taken back by itself, with an [alert](alerts.md), if its copies stop passing their checks or clearly more of its answers are server errors than the old version's. A minute needs at least 20 requests to be compared. The service's page in Deploy shows how far it is, and lets you give it to everyone straight away or take it back.

A few things to know:

- The first deploy with `rollout` goes out as usual, because there's nothing to compare it with yet.
- Both versions use the same secrets and databases, so a [migration](jobs.md) has to work for both. It runs once, before the new version starts.
- Your other services, and visitors on [other ports](domains.md#other-ports), keep using the old version until the new one replaces it.
- Visitors are told apart by their IP address, so people behind the same one get the same version.
- It needs room for the extra copies. Services with volumes, numbered copies or GPUs can't use it.

## Going back

Open an earlier deploy and choose **Roll back to this**. New commits then wait until you deploy one, so the bad commit doesn't come straight back.

![The list of deploys, with the newest one marked as live](../images/server-deploys.webp)

A rollback changes what's running, not what's in your database. If a migration did the damage, [take the database back](backups.md) as well.

## Stopping

**Stop deploying** leaves everything running, but the cluster no longer looks after it. It won't move or restore those services when a server goes offline.
