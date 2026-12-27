# The cluster API

A service or a script can see and change your cluster over a small HTTP API. Use it to build your own tools, like a page that shows every deploy or a worker that starts jobs.

New fields and new kinds of events can appear at any time, so ignore the ones you don't know. Nothing is taken away.

## From a service

Say what the service may do with `api`:

```toml
[services.dashboard]
image = "ghcr.io/acme/dashboard:1"
port = 3000
api = ["see", "logs"]
```

It then gets the API's address in `INNOS_API_URL` and a token of its own in `INNOS_TOKEN`:

```sh
curl -H "Authorization: Bearer $INNOS_TOKEN" "$INNOS_API_URL/services"
```

| Permission | What it allows |
| --- | --- |
| `see` | Services, servers, jobs, deploys and events |
| `logs` | What services logged |
| `operate` | Restarting services, and starting and stopping jobs |
| `deploy` | Deploying a project |

Give a service as little as it needs.

- To keep it to one project, write `api = { allow = ["deploy"], project = "shop" }`.
- Jobs can have `api` too. A job made with `from` gets the same as its service.
- The token only works inside the cluster, and stops working when you take `api` out of the file.
- **If a token leaks,** delete `INNOS_API_KEY` from the server vault. Every service with `api` restarts with a new one.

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

- `INNOS_API_URL` already ends in `/v1`, so add only what comes after it.
- A service in a project goes by its full name, like `shop-api`.
- Errors have an error status and look like `{"error": "job_not_found"}`, sometimes with a `detail`.

Every server describes the whole API at `/api/v1/openapi.json`, which most languages can turn into a client.
