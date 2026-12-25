# Events, webhooks and checks

The cluster keeps a list of what happens in it, like deploys, jobs that fail and servers that go away. You can read it, have it sent to you, or have a say before a deploy starts.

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

`GET /v1/events` in [the API](api.md) needs the `see` permission. Ask for a stream to hear about each event as it happens:

```sh
curl -N -H "Authorization: Bearer $INNOS_TOKEN" -H "Accept: text/event-stream" "$INNOS_API_URL/events"
```

The stream ends after ten minutes. Connect again with the last id in `Last-Event-ID`, and you won't miss anything.

You can also ask for them in pages. Pass the `next` you were given as `after`, and `wait=30` to have the answer held for up to 30 seconds until there's something new. Start with `after=0` for everything the cluster still has.

The newest 10,000 events are kept. If you've been away for longer than that, `missed` is true, so look at everything again instead of trusting what you had.

## Having them sent to you

Name a service of your own, or an address anywhere:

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

Without `events` you get all of them, and without `project` you get them from the whole cluster. Each request has one event in it, and they come in order. A new webhook starts with what happens next.

Answer with any 2xx status within 15 seconds. If you don't, the same event is sent again until you do, with up to five minutes in between. The ones after it wait, and an alert tells you about it. An event can come twice, so remember the last `id` if that matters.

With `secret`, requests are [signed in the same way as alerts](alerts.md#receiving-them-yourself). Put the secret in the server vault.

To send alerts to a chat, the webhook in Settings is easier, because it knows what Slack and Discord expect.

## Checking a deploy first

A check is asked before each deploy, and can refuse it. Use one to insist on your own rules, like only allowing images that you've scanned:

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
    "by": "ada",
    "title": "Deployed shop",
    "project": "shop",
    "commit": null,
    "rollback_of": null,
    "changes": ["Update shop-api"]
  },
  "services": ["shop-api"],
  "file": "[services.shop-api]\n…"
}
```

Answer with `{"allow": true}`, or `{"allow": false, "reason": "shop-api uses an image that hasn't been scanned."}`. Whoever is deploying sees the reason, and nothing changes in the cluster.

A check has ten seconds to answer, or as long as you set in `timeout`, up to `"60s"`. If it doesn't answer, the deploy is refused. Set `otherwise = "allow"` if you'd rather have it go ahead.

- `token` is sent as `Authorization: Bearer`, so your check knows that it's the cluster asking.
- The checks in the file that's deployed now are the ones that count. A new check starts with the deploy after the one that adds it, and a deploy can't get out of a check by removing it.
- Plans don't ask checks.

If a check is broken and in the way, an admin can go around it with `inn os deploy apply deploy.toml --skip-checks`. That works for rolling back too.

Checks and webhooks belong to the cluster, so a [project](projects.md) can't have its own.
