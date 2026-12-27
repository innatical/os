# Moving a Postgres database in

You can bring in a database from another server while your apps keep using it. innaticalOS copies everything and follows along with changes. Switching over at the end takes a few seconds.

## Before you start

The old server needs:

- Postgres 10 or newer, and no newer than the database you're moving into,
- `wal_level = logical`, which needs a restart if it isn't set already,
- a superuser login,
- a way for your cluster to reach it, like your tailnet.

The new database needs the same extensions. It has the ones that come with Postgres, like `pg_trgm` and `postgres_fdw`, and [pgvector](https://github.com/pgvector/pgvector). For PostGIS, set [`postgis = true`](databases.md#maps-and-places).

**Don't change the schema on the old server until the move is over**, because those changes aren't copied.

These steps use the server's API, so [sign in](command-line.md#calling-the-api) first and keep the token:

```sh
TOKEN=$(curl -s https://<server>/api/login --json '{"username": "ada", "password": "<password>"}' | jq -r .token)
```

## Start copying

In these examples, `main` is your Postgres service and `shop` is the database inside it. That database has to be new or empty.

```sh
curl https://<server>/api/services/main/database/imports \
  -H "Authorization: Bearer $TOKEN" \
  --json '{"database": "shop", "from": "postgres://postgres:<password>@100.64.0.5:5432/shop?sslmode=require"}'
```

You may get back a list of tables without a primary key, because Postgres can't follow changes to those. Add primary keys if you can. Otherwise send `"full_identity": true`, which is slower but works.

## Wait for it to catch up

```sh
curl -H "Authorization: Bearer $TOKEN" https://<server>/api/services/main/database/imports
```

This shows how many tables have been copied and how many bytes you're behind. A big database can take hours, and your apps don't notice.

## Switch over

1. When it has nearly caught up, run this. The old database becomes read-only and its connections close.

   ```sh
   curl -X POST -H "Authorization: Bearer $TOKEN" https://<server>/api/services/main/database/imports/shop/cutover
   ```

2. Wait while innaticalOS brings over the last changes and compares the number of rows in every table.
3. Point your apps at the new database. The old one stays read-only, so nothing writes to it by mistake.

If any count is different, it stops and tells you which tables. Nothing has switched yet, so run it again or cancel.

## Cancelling

```sh
curl -X DELETE -H "Authorization: Bearer $TOKEN" https://<server>/api/services/main/database/imports/shop
```

This makes the old database writable again and removes the replication from both sides. Tables that were already copied stay until you drop them.
