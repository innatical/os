# Writing a disk provider

[Cloud disks](deploy-file.md#cloud-disks) work on DigitalOcean, AWS, Google Cloud and Azure without a provider. For another cloud, or for storage of your own that servers can attach over the network, you can write a provider. It's a small web service that answers a few requests, and you can write it in any language.

innaticalOS decides when a disk moves, and formats, mounts and grows it. Your provider only passes the request on to whatever makes the disks.

## Adding it

Run the provider as a service in the cluster's own deploy file, then name it in `[disks]`:

```toml
[disks.acme]
service = "acme-disks"
token = "${ACME_DISKS_TOKEN}"

[services.acme-disks]
image = "ghcr.io/acme/disks:1"
port = 8080
background = true
copies = 2
reached_by = []

[services.files]
image = "ghcr.io/acme/files:1"
port = 3000
volumes = { data = { path = "/data", disk = "10g", provider = "acme" } }
```

If the provider runs somewhere else, use `url = "https://disks.example.com"` in place of `service`. Put the token in the server vault. innaticalOS sends it with every request as `Authorization: Bearer`, so check it.

A provider can't keep its own data on a disk that it provides. Look things up in the cloud account instead of remembering them, so any copy of it can answer.

## The requests

Everything is JSON, and sizes are in whole gigabytes.

| Request | Sent with it | What it does |
| --- | --- | --- |
| `POST /machines/find` | `name`, `addresses`, `hardware` | Finds out which of your machines a server is |
| `GET /disks?name=…&zone=…` | | Finds a disk by its name |
| `GET /disks/{id}` | | Finds a disk by its id |
| `POST /disks` | `name`, `zone`, `size` | Makes a disk |
| `POST /disks/{id}/attach` | `machine`, `zone` | Attaches it to a machine |
| `POST /disks/{id}/detach` | `machine`, `zone` | Detaches it |
| `POST /disks/{id}/resize` | `size`, `zone` | Makes it bigger |
| `DELETE /disks/{id}` | | Deletes it |

Answer 404 for a disk or machine you don't have. For any other problem, answer with an error status and `{"error": "what went wrong"}`. People see that text in Deploy.

### Finding a machine

A server sends its name, its addresses, and what its hardware says about itself:

```json
{
  "name": "nova",
  "addresses": ["10.0.0.4", "203.0.113.10"],
  "hardware": { "vendor": "Acme", "product": "Cloud Server", "uuid": "0b7f…" }
}
```

Answer with the machine's id, its zone, and how many disks it can have in total:

```json
{ "id": "srv-1234", "zone": "eu-1", "slots": 8 }
```

A disk only moves between machines in the same zone. If all your servers can reach every disk, use the same zone for all of them.

### Describing a disk

The requests that find or make a disk answer with this:

```json
{
  "id": "disk-5678",
  "size": 10,
  "attached_to": ["srv-1234"],
  "device": "/dev/disk/by-id/acme-disk-5678"
}
```

`device` is where the disk shows up on the server. You can leave it out until the disk is attached. It has to be the same path every time, so use one under `/dev/disk/by-id` and not `/dev/sdb`, which can change.

Attaching, detaching and resizing can answer before they're finished. innaticalOS asks for the disk again until `attached_to`, `device` or `size` is right, for up to five minutes.

## What it has to get right

- **Tell the truth in `attached_to`.** innaticalOS starts a service once the disk is only on its new server. If the provider says a disk is free while a server is still writing to it, the data will be damaged.
- **Allow every request twice.** An answer can get lost on the way. Making a disk with a name that exists has to answer with that disk, and detaching or deleting one that's already gone isn't an error.
- **Detach even if the machine is off.** That's when a disk has to move. Only say it's detached once the old machine can't write to it anymore.

## Trying it

```sh
inn os disks try acme --on nova
```

This makes a disk of 1 GB, attaches it to that server, makes it bigger, detaches it and deletes it. It sends most requests twice and tells you which answers were wrong. It doesn't touch your services, but your cloud may charge you for the disk.

If the provider stops answering, running services aren't affected. Disks just can't be made or moved until it's back.
