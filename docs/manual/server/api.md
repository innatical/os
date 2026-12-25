# The cluster API

A service or a script can look at your cluster and change it over a small HTTP API. Use it to build what your team needs on top of innaticalOS, like a page that shows every deploy, or a worker that starts jobs.

This API only changes by adding to it. New fields and new kinds of events can appear at any time, so ignore the ones you don't know.

## From a service

Say what the service may do with `api`:

```toml
[services.dashboard]
image = "ghcr.io/acme/dashboard:1"
port = 3000
api = ["see", "logs"]
```

It then gets two environment variables. `INNOS_API_URL` is the address of the API, and `INNOS_TOKEN` is a token that only works for this service:

```sh
curl -H "Authorization: Bearer $INNOS_TOKEN" "$INNOS_API_URL/services"
```

| Permission | What it allows |
| --- | --- |
| `see` | Services, servers, jobs, deploys and events |
| `logs` | What services logged |
| `operate` | Restarting services, and starting and stopping jobs |
| `deploy` | Deploying a project |

Give a service as little as it needs. To keep it to one project, write `api = { allow = ["deploy"], project = "shop" }`. Jobs can have `api` too, and a job made with `from` gets the same as its service.

The token stops working as soon as you take `api` out of the file. It only works on the service network, so it's no use to anyone outside the cluster. If one leaks, delete `INNOS_API_KEY` from the server vault. Every service with `api` is then restarted with a new token.

### In a project

A [project](projects.md) can only use the API if the cluster's own file lets it:

```toml
[projects.shop]
api = ["see", "operate"]
```

Its services then ask for `api` like any other, and only ever reach their own project.

## From a script

Outside the cluster, use a developer token with a [role](people.md#roles):

```sh
inn os tokens create nightly --role operator --project shop
curl -H "Authorization: Bearer <token>" https://<server>/api/v1/services
```

## What it can do

| Request | What it does |
| --- | --- |
| `GET /v1` | Says who the token belongs to and what it may do |
| `GET /v1/services` | Lists services and databases, with where they run |
| `GET /v1/services/{service}` | Shows one of them |
| `POST /v1/services/{service}/restart` | Restarts one |
| `GET /v1/services/{service}/logs` | Reads what it logged |
| `GET /v1/servers` | Lists the servers |
| `GET /v1/jobs` | Lists the jobs |
| `GET /v1/jobs/{job}/runs` | Lists a job's runs |
| `POST /v1/jobs/{job}/runs` | [Starts a job](jobs.md#when-something-asks-for-it) |
| `GET /v1/jobs/{job}/runs/{id}` | Shows one run, with its log |
| `DELETE /v1/jobs/{job}/runs/{id}` | Stops a run |
| `GET /v1/deploys` | Lists recent deploys |
| `PUT /v1/projects/{project}` | Deploys a project |
| `GET /v1/events` | Reads [what happens](events.md) |

`INNOS_API_URL` already ends in `/v1`, so inside the cluster you add only what comes after it. A service in a project goes by its full name, like `shop-api`.

Every server describes the whole API at `/api/v1/openapi.json`, which most languages can turn into a client.

When something goes wrong, you get an error status and `{"error": "job_not_found"}`. Sometimes there's a `detail` with more to read.
