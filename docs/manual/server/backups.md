# Backups

innaticalOS backs up every service once a day without being asked. That covers mistakes and bad updates. It doesn't cover losing the server, so the most useful thing you can do on this page is connect a bucket.

![This server's backups undo a mistake, other servers cover losing one, and a bucket covers losing everything](../images/backups.webp)

## What you have already

Backups run in the three hours from 3am UTC. A service pauses for a moment while its data is copied, and a database keeps running. Each backup only stores what changed since the last one.

You keep the newest from each of the last 24 hours, 7 days, 4 weeks and 3 months. **Settings > Backups** changes how often they run, when, and how many to keep. There's also a backup before every update and before every restore.

![The backup schedule in Settings, with how often backups run and when they start](../images/server-backups.webp)

In a cluster, copies go to other servers as well.

Files in people's home folders aren't part of this. For services you [brought in from Docker Compose](services.md), backups include folders they use inside their own project folder, but not folders from elsewhere on the server, such as a media library.

## Restoring

Pick a backup in **Settings > Backups** and restore it. The service goes back to how it was then, and whatever has changed since is replaced. How it is now is saved first, so you can undo it.

Postgres and MySQL databases can go back to any second in the last 7 days. That's the one you want after a bad migration, because you can pick the moment just before it ran. Open the database in Deploy, or run:

```sh
inn os db rewind main --to "2026-12-21 10:00"
```

Redis databases can only go back to a backup.

## Sending them somewhere else

Under **Offsite backups**, choose your storage provider and enter a bucket and its access keys. Amazon S3, Cloudflare R2, DigitalOcean Spaces, Backblaze B2 and anything else that speaks S3 will do.

From then on, backups go to the bucket as soon as they're made, and databases send their changes every minute. The bucket keeps more history too, with 30 days, 12 weeks and 12 months, and databases can go back to any point in the last 14 days.

Everything is encrypted before it leaves the server. When you connect the bucket, you're shown a **recovery key**. Save it somewhere that isn't the server. The bucket is useless without it, which is the point, and that's just as true for you.

## If you lose everything

Install innaticalOS on a new server and open **Settings > Backups**. Connect the same bucket with its access keys and your recovery key. Then choose how much you want back.

**Bring back a cluster** brings back all of it. The bucket has a copy of your people, roles, secrets, developer tokens, certificates and deploy file, saved within about a minute of a change. They come back first, then the data of every service, and then everything is started. Databases come back with the last changes that reached the bucket. The new cluster can have more or fewer servers than the old one, but add them before you start, and don't deploy anything yourself first.

You keep the password you just set. Everyone else signs in with the one they had. If a service's data can't be restored, nothing is started, and you can try again or go on without that data.

From the [command line](command-line.md) it looks like this:

```sh
inn os backups offsite clusters
inn os backups offsite restore-cluster
```

Some things belong to the old servers, so you set them up again: the link to innaticalCloud, Tailscale, which servers are entries, server labels, synced folders and people's home folders. The audit log isn't in the copy. Data on [cloud disks](deploy-file.md#cloud-disks) isn't restored from the bucket, because those disks outlive your servers and are attached again.

**Restore from the bucket** only brings back services. You can restore them one at a time or choose **Restore everything missing**.

Try this once before you need it, on any spare machine. Restore a single service, look at it, and delete it again. It takes a few minutes, and afterwards you'll know that your recovery key is the right one.

## In the deploy file

A service or database in the [deploy file](deploy-file.md) can set its own:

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

A long `rewind` on a busy Postgres database takes a lot of disk, because every change is kept, and saved at least once a minute. If you have a bucket, keep a short `rewind` on the server and a long one in the bucket. You can also save changes less often with `settings = { archive_timeout = "5min" }`, but if you lose every server you'd then lose up to five minutes of changes instead of one.
