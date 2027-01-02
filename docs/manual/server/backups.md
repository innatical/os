# Backups

Every service is backed up once a day by itself. That covers mistakes and bad updates, but not losing the server. **For that, [connect a bucket](#sending-them-somewhere-else).**

![This server's backups undo a mistake, other servers cover losing one, and a bucket covers losing everything](../images/backups.webp)

## What you have already

| | By default |
| --- | --- |
| When | Between 3am and 6am UTC, and before every update and restore |
| Kept | The newest from each of the last 24 hours, 7 days, 4 weeks and 3 months |
| While it runs | A service with volumes pauses for a moment. Databases and services without volumes keep running |
| In a cluster | Other servers get copies too |

You can change the schedule and how many to keep in **Settings > Backups**.

![The backup schedule in Settings, with how often backups run and when they start](../images/server-backups.webp)

**These aren't backed up:**

- files in people's home folders
- folders outside the project folder of a service you [brought in from Docker Compose](services.md#bringing-in-what-you-already-run), like a media library.

## Restoring

In **Settings > Backups**, click a service to see its backups and restore one. The service goes back to how it was then. How it is now is saved first, so you can undo it.

Postgres and MySQL databases can go back to any second in the last 7 days, like just before a bad migration. Open the database in Deploy, or run:

```sh
inn os db rewind main --to "2026-12-21 10:00"
```

Redis databases can only go back to a backup.

## Sending them somewhere else

1. Under **Offsite**, choose **Set up** and pick your storage provider. Anything that speaks S3 works, like Amazon S3, Cloudflare R2 or Backblaze B2.
2. Enter a bucket and its access keys.
3. Save the **recovery key** you're shown somewhere that isn't the server.

**Without the recovery key, the backups can't be opened**, not even by you. Everything is encrypted before it leaves the server.

Backups then go to the bucket as soon as they're made, and databases send their changes every minute. The bucket keeps 30 days, 12 weeks and 12 months, and databases can go back to any point in the last 14 days.

### Locking the bucket

Anyone who takes over the server can also delete what's in the bucket. If your provider has bucket lock rules, like Cloudflare R2, lock `backups/`, `chunks/`, `logs/` and `cluster/` inside your prefix for 30 days. **Don't lock the whole bucket**, because innaticalOS has to delete its own files in `locks/`.

Old backups then stay until their lock ends. Data that hasn't changed for longer than that was only uploaded once, so its lock has already ended.

## If you lose everything

1. Install innaticalOS on a new server.
2. Open **Settings > Backups** and connect the same bucket with your recovery key.
3. Choose **Bring back a cluster** for everything, or **Restore from the bucket** for single services.

To bring back a whole cluster, add all its servers first and don't deploy anything yourself. It can have more or fewer servers than before.

It comes back with its people, roles, secrets, developer tokens, certificates, deploy file and data, up to about the last minute. You keep the password you just set, and everyone else has their old one. If some data can't be restored, nothing starts until you try again or go on without it.

```sh
inn os backups offsite clusters
inn os backups offsite restore-cluster
```

You set these up again yourself:

- the link to innaticalCloud, and Tailscale
- which servers are entries, and server labels
- synced folders and people's home folders.

The audit log is lost.

[Cloud disks](deploy-file.md#cloud-disks) outlive your servers, so they're attached again with everything on them. If they're gone too, the data comes from the bucket.

- **If a lost server still exists in your cloud account, delete it or detach its disks first.** innaticalOS doesn't take a disk from a machine it doesn't know, because the old cluster could still be running.
- Disks from your own [provider](disk-providers.md) aren't checked, so the service waits for them.

**Try it once before you need it.** Restore one service on a spare machine and delete it again. That proves your recovery key is the right one.

## In the deploy file

A service or database in the [deploy file](deploy-file.md) can have its own schedule:

```toml
[databases.main.backups]
every = "7d"
days = ["sunday"]
start = 1
keep = { weekly = 2 }
rewind = "7d"
```

| Setting | What it does |
| --- | --- |
| `every` | `1h`, `2h`, `4h`, `6h`, `12h`, `1d` or `7d` |
| `days` | The days backups may start on |
| `start`, `hours` | When the window opens, in UTC, and how many hours it stays open. If `every` is shorter than a day, it's open all day unless you set `hours` |
| `keep` | How many `hourly`, `daily`, `weekly` and `monthly` backups to keep |
| `rewind` | How far back a Postgres or MySQL database can go to any second |
| `bucket` | A `keep` and `rewind` for the bucket, like `{ keep = { monthly = 12 }, rewind = "30d" }` |

Whatever you leave out keeps its default. Settings shows these backups but can't change them.

A long `rewind` on a busy Postgres database takes a lot of disk. You can save space in two ways:

- Keep a short `rewind` on the server and a long one in the bucket. With a bucket, the changes also never take more than about 20% of the disk they're on. The oldest ones go first, once they're in the bucket, and going back that far takes longer because they're downloaded again.
- Save changes less often with `settings = { archive_timeout = "5min" }`. If you lose every server, you then lose up to five minutes of changes instead of one.
