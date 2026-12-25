# Jobs and migrations

A job runs a container that's supposed to finish, on a schedule, before a deploy, or whenever your code asks for it.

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

## When something asks for it

A job with `on_demand` waits until one of your services asks for it, or you do. Use it for work that takes a while and shouldn't happen inside a web request, like making a video smaller:

```toml
[services.web]
image = "ghcr.io/acme/web:1"
port = 3000
api = ["operate"]

[jobs.resize]
from = "web"
command = ["bin/resize"]
on_demand = true
parallel = 4
retries = 3
timeout = "20m"
```

The service starts it through [the API](api.md):

```sh
curl -H "Authorization: Bearer $INNOS_TOKEN" --json '{"args": ["video-812"], "key": "video-812"}' \
  "$INNOS_API_URL/jobs/resize/runs"
```

Everything in the request is optional:

- `args` go after the job's command.
- `env` sets variables for this run. They're stored with the run, so don't put secrets in them.
- `key` makes it safe to ask twice. While the job still has a run with that key, you get that one back instead of a new one.
- `count` starts up to 100 runs together. Each has its own `INNOS_RUN_NUMBER`, and `INNOS_RUN_COUNT` says how many there are, so they can divide the work.

`args` and `env` can be 16 KB together, so pass the id of a row or the name of a file for anything bigger.

`parallel` is how many runs the cluster has going at once, and it's 1 if you don't say. Others wait in line, up to 1000 of them. With `retries`, a run that fails is tried again after 10 seconds, then less and less often. `INNOS_RUN_ATTEMPT` says which try it is.

**With `retries`, a run can happen twice.** If its server is lost, the cluster can't know how far it got, so it starts the run again somewhere else once the server has been offline for a minute. Make sure that a second try does no harm.

`parallel` and `retries` work for jobs with a `schedule` too.

## Seeing what happened

A failed run raises [an alert](alerts.md). The last 20 runs of each job are kept, with how they ended and the end of their log. For a job with a line, up to 500 are kept for a day, or as long as you set in `keep`, like `keep = "7d"`. Only the last 20 keep their log.

```sh
inn os deploy jobs
inn os deploy run migrate
inn os deploy run resize --key video-812 -- video-812
inn os deploy runs resize
inn os deploy stop-run resize <id>
```
