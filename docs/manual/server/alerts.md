# Alerts

When something needs you, like a failed job or a disk that's almost full, it shows up in control center and in **Settings > Alerts**.

![Control center showing that a database can't save changes because its server is offline](../images/server-notifications.webp)

To hear about it anywhere else, paste a Slack or Discord webhook on the same page and choose **Send a test**.

![Alerts in Settings, with a box for the webhook's address and a list of recent alerts](../images/server-alerts.webp)

You get one message when a problem starts and one when it's over. In Discord it's a single message, which turns from red or amber to green and says how long the problem lasted. Discord doesn't notify you again when that happens.

## Receiving them yourself

innaticalOS can also post alerts to your own address as JSON. You're shown a signing secret once when you set the webhook. Use it to check that a request really came from your server.

| Header | What it holds |
| --- | --- |
| `X-Innos-Timestamp` | The time in Unix seconds |
| `X-Innos-Signature` | `sha256=<hex>`, an HMAC-SHA256 of the timestamp, a dot and the raw body, with the whole secret as the key |

```python
expected = "sha256=" + hmac.new(secret.encode(), f"{timestamp}.".encode() + body, hashlib.sha256).hexdigest()
ok = hmac.compare_digest(expected, signature) and abs(time.time() - int(timestamp)) < 300
```

Reject anything more than five minutes old, as this does, so nobody can send a recorded request again.

If the secret leaks, rotate it on the same page. The old one stops working right away.
