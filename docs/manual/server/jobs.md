# Jobs and migrations

A job runs a container that's supposed to finish. It can run [on a schedule](#on-a-schedule), [before a deploy](#before-a-deploy), or [when your code asks for it](#when-something-asks-for-it).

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

| Setting | What it does |
| --- | --- |
| `schedule` | The five cron fields, or a shortcut like `@hourly` or `@daily` |
| `timezone` | It's UTC unless you set it |
| `timeout` | Stops the job after this long. It's an hour unless you set it |
| `overlap` | Set it to `"allow"` to start a run while the last one is still going. Otherwise that run is skipped |
| `on` | Which servers it can run on, like for a service |

To use the image, secrets and databases of a service you already have, write `from`:

```toml
[jobs.report]
from = "api"
command = "bin/report"
schedule = "@hourly"
```

Each run happens once, on one server. If the whole cluster was down, the job runs once when it's back, however many runs it missed.

## Before a deploy

Use `before` for a migration that has to finish before the new version starts:

```toml
[jobs.migrate]
from = "api"
command = ["bin/migrate"]
before = ["api", "worker"]
```

The job runs once when a deploy changes any of those services.

![The old version keeps running while the migration job finishes, and then the new version starts](../images/migration.webp)

**A migration has to work with the version that's still running.** Add a column in one deploy, and remove the old one in a later deploy.

If it fails, the services stay on the version they had, and it's tried again after a minute, then less and less often. Once you've fixed the problem, you can run the job yourself and the deploy carries on.

## When something asks for it

Use `on_demand` for work that takes too long for a web request, like making a video smaller:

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

| Field | What it does |
| --- | --- |
| `args` | Goes after the job's command |
| `env` | Sets variables for this run. They're stored with it, so don't put secrets in them |
| `key` | Makes it safe to ask twice. If the job still has a run with that key, you get that one back |
| `count` | Starts up to 100 runs together. `INNOS_RUN_NUMBER` and `INNOS_RUN_COUNT` let them divide the work |

`args` and `env` can be 16 KB together. For anything bigger, pass the id of a row or the name of a file.

These two work for jobs with a `schedule` too:

- `parallel` is how many runs can go at once. It's 1 unless you set it, and up to 1000 more wait in line.
- `retries` tries a failed run again after 10 seconds, then less and less often. `INNOS_RUN_ATTEMPT` says which try it is.

**With `retries`, a run can happen twice**, so make sure a second try does no harm. If its server is offline for a minute, the run starts again somewhere else, and nobody knows how far the first one got.

## Seeing what happened

```sh
inn os deploy jobs
inn os deploy run migrate
inn os deploy run resize --key video-812 -- video-812
inn os deploy runs resize
inn os deploy stop-run resize <id>
```

A failed run raises [an alert](alerts.md). The last 20 runs of each job are kept, with the end of their logs.

For a job with a line, up to 500 runs are kept for a day, or as long as you set in `keep`, like `keep = "7d"`. Only the last 20 keep their log.
