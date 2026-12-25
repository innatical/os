# Moving a Postgres database in

You can bring in a database that lives somewhere else while your apps keep using it. innaticalOS copies everything, then follows along as changes are made. When you're ready, you switch over, which takes a few seconds.

## Before you start

The old server needs:

- Postgres 10 or newer, and no newer than the database you're moving into,
- `wal_level = logical`, which needs a restart if it isn't set already,
- a superuser login,
- a way for your cluster to reach it, like your tailnet.

Any extensions the old database uses have to be available in the new one too. innaticalOS has the ones that come with Postgres, like `pg_trgm`, `pgcrypto`, `hstore` and `postgres_fdw`, and it has [pgvector](https://github.com/pgvector/pgvector), which is called `vector`. For PostGIS, set [`postgis = true`](databases.md#maps-and-places) on the new database.

Don't change the schema on the old server until the move is over. Changes to tables themselves aren't copied.

These steps use the server's API, so sign in first and keep the token it gives you. [The command line](command-line.md#calling-the-api) has more on that.

```sh
TOKEN=$(curl -s https://<server>/api/login --json '{"username": "ada", "password": "<password>"}' | jq -r .token)
```

## Start copying

Pick a name inside your Postgres service that's new or empty, and use it here instead of `shop`. The service is called `main` in these examples.

```sh
curl https://<server>/api/services/main/database/imports \
  -H "Authorization: Bearer $TOKEN" \
  --json '{"database": "shop", "from": "postgres://postgres:<password>@100.64.0.5:5432/shop?sslmode=require"}'
```

You may get back a list of tables without a primary key. Postgres can't follow updates and deletes on those, and the old server would start refusing them. Adding primary keys is the best fix. If you can't, send `"full_identity": true` and those tables log whole rows instead, which is slower but works.

## Wait for it to catch up

```sh
curl -H "Authorization: Bearer $TOKEN" https://<server>/api/services/main/database/imports
```

This shows how many tables have been copied and how many bytes behind the old server you are. A big database can take hours, and your apps don't notice.

## Switch over

When it has nearly caught up:

```sh
curl -X POST -H "Authorization: Bearer $TOKEN" https://<server>/api/services/main/database/imports/shop/cutover
```

The old database becomes read-only and its connections are closed. innaticalOS waits for the last changes, compares the number of rows in every table, brings over the sequences and refreshes materialized views.

If any count is different, it stops there and tells you which tables. Nothing has switched yet. The old database stays read-only until you run it again or cancel.

Now point your apps at the new database. The old one stays read-only, so nothing can write to it by mistake.

## Cancelling

```sh
curl -X DELETE -H "Authorization: Bearer $TOKEN" https://<server>/api/services/main/database/imports/shop
```

This removes the replication from both sides and makes the old database writable again. The tables that were already copied stay until you drop them.
