# Prometheus and tracing

Stats and [alerts](alerts.md) are enough for most people. If you have monitoring of your own, the cluster can feed it.

![The Stats app, with graphs for the processor, memory, storage and network](../images/server-stats.webp)

## Prometheus

| Address | What it has |
| --- | --- |
| `/metrics` | One server's containers, databases, backups, alerts, processor, memory and disks |
| `/metrics/cluster` | The same from every server, labelled by server |

Both are on the address you open the control panel at. You need the cluster's scrape token, which an admin reads from `GET /api/metrics/token` ([how to call it](command-line.md#calling-the-api)). A `POST` to the same address replaces it.

```yaml
scrape_configs:
  - job_name: innos
    scheme: https
    authorization:
      credentials: innm_...
    static_configs:
      - targets: ["tower.your-tailnet.ts.net"]
```

[Tailscale](tailscale.md) is the easiest way to scrape, because Prometheus already trusts the certificate there. If the server made its own certificate, trust that one in `tls_config`.

## Tracing

A trace shows where the time went when one request passes through several services. Run an OpenTelemetry collector as a service, and name it in the cluster's main file:

```toml
[services.collector]
image = "otel/opentelemetry-collector-contrib:0.140.0"
background = true
port = 4318
files = { "/etc/otelcol-contrib/config.yaml" = "collector.yaml" }

[traces]
service = "collector"
```

The collector now gets how long each request through a domain took to answer. The service gets the trace in the `traceparent` header.

To see what happens inside a service, it has to send traces itself, usually with an OpenTelemetry library. Turn it on for each service:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
traces = true
```

That sets the variables those libraries read, which are `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_PROTOCOL`, `OTEL_SERVICE_NAME` and `OTEL_RESOURCE_ATTRIBUTES`. Anything you set in `env` wins. If the collector has `reached_by`, list the service there.

You can also send traces straight to a company that keeps them:

```toml
[traces]
url = "https://otel.example.com"
headers = { x-api-key = "${TRACES_KEY}" }
share = 0.1
```

- `share` is how many requests to keep, one in ten here. It's all of them unless you set it.
- The secret comes from the server vault. Services with `traces = true` don't get it, so give them their own key in `OTEL_EXPORTER_OTLP_HEADERS`.
- Traces have the path of each request, but never what comes after a `?`.
