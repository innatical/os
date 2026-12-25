# Moving from Kubernetes

If you know Kubernetes, you already know most of what a [cluster](clusters.md) does here. The difference is that you describe a service once, in one section of a [deploy file](deploy-file.md), and the cluster works out the rest.

## One service, side by side

This is a web service with three copies, a domain with a certificate, a health check and a migration:

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: api
spec:
  replicas: 3
  selector:
    matchLabels: { app: api }
  template:
    metadata:
      labels: { app: api }
    spec:
      initContainers:
        - name: migrate
          image: ghcr.io/acme/api:1.4
          command: ["bin/migrate"]
          envFrom:
            - secretRef: { name: api }
      containers:
        - name: api
          image: ghcr.io/acme/api:1.4
          ports:
            - containerPort: 3000
          env:
            - { name: LOG_LEVEL, value: info }
          envFrom:
            - secretRef: { name: api }
          resources:
            requests: { memory: 256Mi, cpu: 250m }
            limits: { memory: 512Mi }
          livenessProbe:
            httpGet: { path: /healthz, port: 3000 }
---
apiVersion: v1
kind: Service
metadata:
  name: api
spec:
  selector: { app: api }
  ports:
    - port: 3000
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: api
  annotations:
    cert-manager.io/cluster-issuer: letsencrypt
spec:
  tls:
    - hosts: [api.example.com]
      secretName: api-tls
  rules:
    - host: api.example.com
      http:
        paths:
          - path: /
            pathType: Prefix
            backend:
              service: { name: api, port: { number: 3000 } }
```

Here, all of it is this:

```toml
[services.api]
image = "ghcr.io/acme/api:1.4"
port = 3000
copies = 3
domains = ["api.example.com"]
env = { LOG_LEVEL = "info" }
secrets = ["API_KEY"]
memory = "512m"
needs = { memory = "256m", cpus = 0.25 }
health = { http = "/healthz" }

[jobs.migrate]
from = "api"
command = ["bin/migrate"]
before = ["api"]
```

The migration runs once for each new version, not once for each copy.

## What becomes what

| In Kubernetes | Here |
| --- | --- |
| Deployment | A [service](deploy-file.md) with `copies` |
| StatefulSet | A service with [`numbered = true`](deploy-file.md#numbered-copies) or `volumes`, or a [database](databases.md) |
| Sidecars and init containers | [`with`](deploy-file.md#several-containers-in-one-service), and `first = true` |
| DaemonSet | [`copies = "every"`](deploy-file.md#where-it-runs) |
| Job, CronJob | A [job](jobs.md) with `schedule` or `before` |
| Jobs that your code creates | A job with [`on_demand`](jobs.md#when-something-asks-for-it) |
| Service | Nothing to write. Others reach it at `api.innos:3000` |
| UDP ports on a Service | [`ports = ["8125/udp"]`](deploy-file.md#reaching-it) |
| LoadBalancer or NodePort | [`public`](domains.md#other-ports) |
| Ingress and certificates | [`domains`](domains.md), and [`certificate`](domains.md#using-your-own-certificate) for your own |
| Ingress annotations for limits, addresses, sign-in and redirects | [`visitors`](visitors.md) |
| Cookie affinity | [`sticky`](visitors.md#staying-on-one-copy) |
| Removing unused images | Nothing to set. It's [done for you](help.md#the-disk-is-full) |
| DNS records | [`dns`](domains.md#letting-innaticalos-look-after-dns) |
| ConfigMap | `env`, or `files` for whole files |
| Secret | [`secrets`](secrets.md), kept in a vault and not in the file |
| Secrets mounted as files | [`file`](secrets.md#as-a-file) on a secret |
| PersistentVolumeClaim | [`volumes`](deploy-file.md#keeping-data), with a `disk` if it should outlive its server |
| `ReadWriteMany` volumes | [Shared storage](deploy-file.md#shared-storage) |
| Requests and limits | [`needs`](deploy-file.md#choosing-a-server), and `memory` and `cpus` |
| ResourceQuota | [`most`](projects.md#limiting-a-project) for a project |
| PriorityClass | [`priority`](deploy-file.md#choosing-a-server) |
| Liveness and startup probes | [`health`](deploy-file.md#health-checks), with `start` for slow starters |
| Readiness probe | [`ready`](deploy-file.md#pausing-traffic) |
| Node labels, selectors and affinity | [Labels and `on`](deploy-file.md#zones-labels-and-processors) |
| Topology spread constraints | Nothing to write. Copies are [spread over zones](deploy-file.md#zones-labels-and-processors) |
| HorizontalPodAutoscaler | [A range for `copies`](autoscaling.md#copies) |
| Scaling to zero with an add-on | [`min = 0`](autoscaling.md#sleeping-when-its-quiet) in that range |
| Cluster autoscaler | [`[servers]`](autoscaling.md#servers) |
| NetworkPolicy | [`reached_by`](deploy-file.md#reaching-it) and [`reaches`](deploy-file.md#limiting-what-it-reaches) |
| Canary releases | [`rollout`](deploys.md#trying-a-version-on-some-visitors-first) |
| Namespace | A [project](projects.md) |
| Overlays for staging | [Environments](projects.md#staging-and-other-environments) |
| Preview namespaces for pull requests | [`[previews]`](projects.md#a-preview-for-each-pull-request) |
| RBAC | [Roles](people.md#roles) |
| ServiceAccount | [`api`](api.md) on a service |
| IRSA and Workload Identity | [`identity`](cloud-access.md) on a service |
| Tracing from an ingress controller | [`[traces]`](monitoring.md#tracing) |
| Watching for changes | [Events](events.md) |
| Admission webhooks | [Checks](events.md#checking-a-deploy-first) |

And the commands you use most:

| In Kubernetes | Here |
| --- | --- |
| `kubectl diff -f` | `inn os deploy plan deploy.toml` |
| `kubectl apply -f` | `inn os deploy apply deploy.toml` |
| `kubectl logs -f` | `inn os logs api -f` |
| `kubectl exec -it` | `inn os exec api` |
| `kubectl port-forward` | `inn os forward api 8080:3000` |
| `kubectl rollout restart` | `inn os services restart api` |
| `kubectl rollout undo` | [Roll back](deploys.md#going-back) in Deploy |
| `kubectl get nodes` | `inn os cluster` |
| `kubectl drain` and `kubectl cordon` | [`inn os cluster empty tower`](clusters.md#emptying-a-server) |
| `kubectl uncordon` | `inn os cluster empty tower --off` |

## What works differently

- **A service is usually one container.** You may not need your sidecars anymore, because logs, certificates and database connections are looked after for you. For the ones you do, add them [next to each copy](deploy-file.md#several-containers-in-one-service).
- **Databases are built in.** With `copies = 2`, a [standby](databases.md#a-standby) on another server has a live copy of everything. If the main server is lost, the standby takes over in about eight seconds, without going back to a backup.
- **Ordinary volumes live on one server.** This is about files that your own services save. If that server is lost, the service comes back from its latest backup. For anything that can't lose its last few hours, use a [cloud disk](deploy-file.md#cloud-disks), or keep it in a database with a standby.
- **Services can be updated without a policy.** New copies start before old ones stop, so there's no disruption budget to write.
- **Names work like in a namespace.** Two [projects](projects.md#names) can both have a service called `api`, and each reaches its own.
- **There are no custom resources.** The deploy file is all there is to learn. If you wrote a controller of your own, it can be an ordinary service that uses [the API](api.md).

## Moving over

You can move one service at a time, and the old cluster keeps running until you're done.

1. [Start a cluster](clusters.md#starting-one) with three servers.
2. Write the deploy file, and check it with `inn os deploy plan`.
3. Add each secret with `inn os secrets set`.
4. Move the data. Postgres can be [copied while it's in use](moving-postgres.md), and the last step there is a switch that takes a few seconds. For files, stop the old service and copy them into the new one:

   ```sh
   kubectl exec files-0 -- tar -C /data -c . | inn os exec files -- tar -C /data -x
   ```

5. Deploy it with a spare domain first, like `api-new.example.com`, and try everything there.
6. Add the real domain to the deploy file, and [switch it over](domains.md#moving-a-domain-here).
7. Once nothing arrives at the old cluster anymore, turn it off.
