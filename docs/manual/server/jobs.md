# Jobs and migrations

A job runs a container that's supposed to finish, either on a schedule or before a deploy.

## On a schedule

```toml
[jobs.cleanup]
image = "ghcr.io/acme/tools:2"
command = ["cleanup", "--older-than", "30d"]
schedule = "0 3 * * *"
timezone = "Europe/London"
timeout = "30m"
secrets = ["API_TOKEN"]
databases = { main = "api" }
```

`schedule` takes the five cron fields or a shortcut like `@hourly` or `@daily`. It's in UTC unless you set `timezone`. A job that's still going after its `timeout` is stopped, and that's an hour if you don't say otherwise.

Often a job needs the same image, secrets and databases as a service you already have. Use `from` and give it only a command:

```toml
[jobs.report]
from = "api"
command = "bin/report"
schedule = "@hourly"
```

Each run happens once, on one server. If the last run is still going when the next is due, the next is skipped, unless you set `overlap = "allow"`. If the whole cluster was down, the job runs once when it's back, no matter how many times it was missed.

`on` limits which servers a job can run on, like it does for a service.

## Before a deploy

Use `before` for a migration that has to finish before the new version starts:

```toml
[jobs.migrate]
from = "api"
command = ["bin/migrate"]
before = ["api", "worker"]
```

When a deploy changes any of those services, the job runs once first. The copies that are already running carry on in the meantime, so **a migration has to work with the version that's still running**. Add a column in one deploy and remove the old one in a later deploy, not both at once.

![The old version keeps running while the migration job finishes, and then the new version starts](../images/migration.webp)

If it fails, the deploy stops there and the services stay on the version they had. It's tried again after a minute, then less and less often. If you've fixed the problem, run the job yourself and the deploy carries on.

## Seeing what happened

A failed run raises [an alert](alerts.md). The last 20 runs of each job are kept, with how they ended and the end of their log.

```sh
inn os deploy jobs
inn os deploy run migrate
```
