# Events, webhooks and checks

The cluster keeps a list of what happens in it, like deploys and failed jobs. You can [read it](#reading-them), [have it sent to you](#having-them-sent-to-you), or [check a deploy before it starts](#checking-a-deploy-first).

## What an event looks like

```json
{
  "id": 4210001,
  "at": 1767000000,
  "type": "job.failed",
  "project": "shop",
  "service": "shop-report",
  "server": "nova",
  "text": "shop-report failed",
  "data": { "run": "0b7f…", "status": "failed", "exit": 1 }
}
```

`text` is for people. Use `type` and `data` in code.

| Type | When |
| --- | --- |
| `deploy.started`, `deploy.finished`, `deploy.failed` | A deploy goes ahead and ends |
| `deploy.stopped` | The cluster stops managing services from a file |
| `service.placed` | A service is given other servers |
| `service.scaled` | The number of copies changes by itself |
| `service.rollout` | A version starts or stops being tried on some visitors |
| `service.removed` | A service is taken out of the file |
| `database.writer` | Another server takes over a database's writes |
| `job.started`, `job.finished`, `job.failed` | A job runs |
| `server.joined`, `server.left` | A server is added or removed |
| `alert.raised`, `alert.resolved` | [An alert](alerts.md) starts or ends |

## Reading them

`GET /v1/events` in [the API](api.md) needs the `see` permission. There are two ways to use it.

**As a stream,** you hear about each event as it happens:

```sh
curl -N -H "Authorization: Bearer $INNOS_TOKEN" -H "Accept: text/event-stream" "$INNOS_API_URL/events"
```

It ends after ten minutes. Connect again with the last id in `Last-Event-ID`, and you won't miss anything.

**In pages,** start with `after=0` for everything the cluster still has. Then pass the `next` you were given as `after`. Add `wait=30` to wait up to 30 seconds for something new.

The newest 10,000 events are kept. If you missed some, `missed` is true, so look at everything again instead of trusting what you had.

## Having them sent to you

To send alerts to Slack or Discord, use [the webhook in Settings](alerts.md) instead. For events, name a service of your own or an address anywhere:

```toml
[webhooks.audit]
service = "audit"
path = "/events"

[webhooks.pager]
url = "https://hooks.example.com/innos"
events = ["deploy.failed", "job.failed", "alert.*"]
project = "shop"
secret = "${PAGER_SECRET}"
```

| Setting | What it does |
| --- | --- |
| `events` | The events you want. You get all of them without it |
| `project` | Only sends events from one project |
| `secret` | Signs requests [in the same way as alerts](alerts.md#receiving-them-yourself). Put it in the server vault |

Each request has one event, and they come in order. A new webhook starts with what happens next.

**Answer with any 2xx status within 15 seconds.** Otherwise the same event is sent again until you do, up to five minutes apart. The ones after it wait, and you get an alert.

An event can come twice, so remember the last `id` if that matters.

## Checking a deploy first

A check is asked before each deploy and can refuse it. Use one for your own rules, like only allowing images that you've scanned:

```toml
[checks.policy]
service = "policy"
path = "/deploy"
token = "${POLICY_TOKEN}"
```

It's sent who's deploying, what changes, and the whole file as it would be:

```json
{
  "deploy": {
    "by": "GitHub Actions in the shop repository",
    "title": "Fix the cart total",
    "author": "Ada",
    "project": "shop",
    "commit": "9f2c1ab04d7e6b1f0c3a58d2e7714b9c6a05f3de",
    "rollback_of": null,
    "changes": ["Update shop-api"]
  },
  "services": ["shop-api"],
  "file": "[services.shop-api]\n…"
}
```

Answer with `{"allow": true}`, or `{"allow": false, "reason": "shop-api uses an image that hasn't been scanned."}`. Whoever is deploying sees the reason, and nothing changes in the cluster.

| Setting | What it does |
| --- | --- |
| `token` | It's sent as `Authorization: Bearer`, so your check knows that it's the cluster asking |
| `timeout` | How long the check has to answer. It's ten seconds unless you set it, and `"60s"` at most |
| `otherwise` | Set it to `"allow"` to deploy anyway if the check doesn't answer. Normally the deploy is refused |

- The checks in the file that's deployed now are the ones that count, so a deploy can't avoid a check by removing it.
- Plans don't ask checks.
- If a check is broken, an admin can skip it with `inn os deploy apply deploy.toml --skip-checks`. That works for rolling back too.

Checks and webhooks belong to the cluster, so a [project](projects.md) can't have its own.
