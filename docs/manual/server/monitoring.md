# Prometheus and tracing

Stats and [alerts](alerts.md) are enough for most people. If you have monitoring of your own, the cluster can feed it.

## Prometheus

Every server also has its numbers at `/metrics`, on the address you open the control panel at.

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

Each request that comes in through a domain now starts a trace, or goes on with the one it's part of. The service gets it in the `traceparent` header, and the collector gets how long the service took to answer.

To see what your service does with that time, it has to send traces itself. Most languages have an OpenTelemetry library for that. Turn it on for each service:

```toml
[services.web]
image = "ghcr.io/acme/web:1.4"
port = 3000
traces = true
```

That sets `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_PROTOCOL`, `OTEL_SERVICE_NAME` and `OTEL_RESOURCE_ATTRIBUTES`, which those libraries read by themselves. Anything you set in `env` wins. If the collector has `reached_by`, list the service there.

You can also send traces straight to a company that keeps them:

```toml
[traces]
url = "https://otel.example.com"
headers = { x-api-key = "${TRACES_KEY}" }
share = 0.1
```

The secret comes from the server vault. Services with `traces = true` get the address but not the headers, so give them their own key in `OTEL_EXPORTER_OTLP_HEADERS`.

`share` is how many requests to keep, one in ten here. It's all of them unless you set it. Traces have the path of each request but never what comes after a `?`.
