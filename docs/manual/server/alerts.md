# Alerts

When something needs you, like a database without its standby, a service that couldn't be deployed, a disk that's almost full or a job that failed, it shows up in control center and in **Settings > Alerts**.

![Control center showing that a database can't save changes because its server is offline](../images/server-notifications.webp)

That only helps when you're looking. To hear about it anywhere else, set a webhook on the same page. Slack and Discord webhooks work as they are, so for most people it's a matter of pasting one in and choosing **Send a test**.

![Alerts in Settings, with a box for the webhook's address and a list of recent alerts](../images/server-alerts.webp)

An alert is sent once when a problem starts and once when it's over.

## Receiving them yourself

innaticalOS posts each alert as JSON. When you set the webhook, you're shown a signing secret once, and you can use it to check that a request really came from your server.

Every request has two headers. `X-Innos-Timestamp` is the time in Unix seconds, and `X-Innos-Signature` looks like `sha256=<hex>`. The signature is an HMAC-SHA256 of the timestamp, a dot and the raw body, with the whole secret as the key.

```python
expected = "sha256=" + hmac.new(secret.encode(), f"{timestamp}.".encode() + body, hashlib.sha256).hexdigest()
ok = hmac.compare_digest(expected, signature) and abs(time.time() - int(timestamp)) < 300
```

Reject anything more than five minutes old, as this does, so nobody can record a request and send it again later.

If the secret leaks, rotate it on the same page. The old one stops working right away.
