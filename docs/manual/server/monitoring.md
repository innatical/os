# Prometheus

Stats and [alerts](alerts.md) are enough for most people. If you already run Prometheus, every server also has its numbers at `/metrics`, on the address you open the control panel at.

![The Stats app, with graphs for the processor, memory, storage and network](../images/server-stats.webp)

They cover containers, databases and how far behind their standbys are, backups, alerts, the cluster's leader, and the machine's processor, memory and disks. `/metrics/cluster` gathers them from every server in one request and labels each by server.

You need the cluster's scrape token, which an admin can read from `GET /api/metrics/token` ([how to call it](command-line.md#calling-the-api)). A `POST` to the same address replaces it.

```yaml
scrape_configs:
  - job_name: innos
    scheme: https
    authorization:
      credentials: innm_...
    static_configs:
      - targets: ["tower.your-tailnet.ts.net"]
```

[Tailscale](tailscale.md) is the easiest way to scrape, because the certificate there is one that Prometheus already trusts. A server on its own at home has made its own certificate, so you'd have to trust that one in `tls_config`.
