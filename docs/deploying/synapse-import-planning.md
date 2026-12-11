# Synapse import: planning the cutover

Part of [Migrating from Synapse](migrating-from-synapse.md).

## Measured times

All numbers below come from a 16-core machine shared with other work, with
PostgreSQL on the same machine. Identical runs varied by 15 to 30%, and by up
to twice that between busy and quiet hours. Treat them as a guide; a dry run
on your own server is the better estimate (see below).

"Release" is an optimised build (the `release-debuginfo` profile). "Debug" is
the development profile, several times slower; it is listed only for
comparison.

### Plain import

Release build, four room workers (the default). The larger databases were
measured on earlier builds of the importer.

| Synapse database | Events | Rooms | Import | Peak memory | `--import-verify-only` |
|---|---|---|---|---|---|
| 1.0 GB | 34,154 | ~1,000 | 8 s | 350 MiB | 11 s, 270 MiB |
| 2.6 GB, one room of 20,000 members and 200,000 messages | 303,000 | 2,044 | 85 to 102 s | 2.4 to 2.5 GB | 52 s, 900 MiB |
| 4.7 GB, one room of 20,000 members and 800,000 messages | 987,047 | 5,000 | 279 to 370 s | 3.1 GB | 39 s, 1.6 GB |
| 9.1 GB, one room of 20,000 members and 2,000,000 messages | 2,355,166 | 11,067 | 916 s | 3.4 GB | 220 s, 4.9 GB |

On the 2.6 GB database, one room worker instead of four took about 10 to 15%
longer.

### Shadow import and delta

A shadow import while Synapse runs, then live changes (messages, a new room,
devices, logouts, account changes), then the delta at cutover. Only the delta
is downtime. Measured on a busy machine (load 20 to 60), four release runs and
three debug runs:

| Database | Build | Plain import | Delta with `--import-verify-delta` (downtime) | Full `--import-verify-only` after |
|---|---|---|---|---|
| 1.0 GB | release | 10 to 38 s | 9 to 17 s | 14 to 32 s |
| 1.0 GB | debug | 55 to 131 s | 22 to 47 s | 122 to 268 s |
| Small (a few hundred events) | release | 10 to 11 s | 7 to 8 s | 2 to 3 s |
| Small, SQLite, live | release | 11 to 12 s | 7 to 8 s | 1 to 2 s |
| Small | debug | 10 to 13 s | 3 to 5 s | 4 to 8 s |
| Small, SQLite, live | debug | 11 to 15 s | 3 to 4 s | 4 to 7 s |
| Small, with MAS, live | release | | 19 to 22 s, full verify included | |
| Small, with MAS, live | debug | | 25 to 33 s, full verify included | |

On the 1.0 GB database the delta's scoped verify took 1.5 to 4.4 s, against
14.4 to 30.9 s for a full verify (release), and 19.5 to 42.3 s against 121.4
to 266.0 s (debug). A delta without `--import-verify` leaves all verifying to
a later `--import-verify-only`.

`--import-verify-delta` re-checks every notification of each room the delta
touches. On the 9.1 GB database a shadow import took 904 s and a delta after
100 new messages took 62 s, but `--import-verify-delta` needed more than 5 GB
of memory, because one room held 1,000,006 notifications.

### Scaling to your server

Import time grows about linearly with the number of events: about 0.4 ms per
event (release build). Bytes per event vary a lot between databases, so
count events rather than going by size:

```sql
SELECT count(*) FROM events;
```

At 3.9 KB per event, that is roughly 42 to 52 minutes for a 25 GB database
and 3.5 to 4.4 hours for 125 GB. These are extrapolations; nothing over
9.1 GB has been measured.

Import memory follows the largest room, not the database's size.
`--import-verify-only` memory grows with the database. Media copy time comes
on top; see [Media](#media).

Media is copied in 8 MiB parts, so a large file adds no noticeable memory.

## Estimating from a rehearsal

A dry run (`--import-dry-run`) is the best estimate for your server. Its
length plus `media_copy_estimate_secs` is the plain import's downtime. The
dry run times a read of the first 256 MiB of media and applies that speed to
all of `media_bytes`; writing the copy adds to it.

`--import-verify` at cutover is a second full pass inside the downtime. On a
large server, import without it, copy Tuwunel's database before starting
Tuwunel, and run `--import-verify-only` on the copy while Tuwunel serves.

Against a live database, the dry run reads one consistent read-only snapshot.
That holds back PostgreSQL's vacuum for as long as the run lasts, so prefer a
copy for very large databases.

Rooms are imported four at a time by default, each on two extra connections
to Synapse's database. `--import-room-workers N` (1 to 64) changes that. More
workers help a server with many rooms when PostgreSQL and the disk have spare
capacity. A single room is never split, so the largest room sets the minimum
time.

Leave room in PostgreSQL's `max_connections`. An import that runs out stops
with `Cannot connect to the database: FATAL 53300: sorry, too many clients
already`. Database errors show PostgreSQL's severity, SQLSTATE code and
message, as its own log does.

PostgreSQL in Docker gets a 64 MB `/dev/shm` by default. A parallel query
over a big room can outgrow it and fail with `could not resize shared memory
segment ... No space left on device`. Give the container more
(`--shm-size=1g`, or `shm_size` in compose), or turn parallel queries off for
the import with `ALTER DATABASE synapse SET max_parallel_workers_per_gather = 0`.
For running the import itself in Docker, see
[Synapse import: Docker](synapse-import-docker.md).

## Media

Media can be copied ahead, while Synapse still runs, into the database the
import will use:

```text
tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
  --synapse-db postgresql://synapse@localhost/synapse --import-media-only
```

Run it as often as you like; each run copies only files not yet copied. At
cutover the import (or delta) copies only media uploaded since, and removes
copies of media Synapse has quarantined or deleted in the meantime. A shadow
import counts as a pre-copy.

### Media in S3

With `media_storage_providers` (synapse-s3-storage-provider and similar),
Synapse may have deleted its local copies. Preflight checks every local media
file:

- All files under `media_store_path`: the import reads them there and only
  warns.
- Some missing: the import reads them from S3 if Tuwunel has a storage
  provider named `synapse_media` for Synapse's bucket, and refuses otherwise.

`--translate-synapse-config` writes that provider from Synapse's S3 provider
config:

```toml
[global.storage_provider.synapse_media.s3]
bucket = "<bucket>"
endpoint = "<endpoint_url, for S3-compatible stores>"
key = "<access_key_id>"
secret = "<secret_access_key>"
base_path = "<prefix, without its trailing />"
```

It reads the bucket in Synapse's layout (`local_content/ab/cd/…`,
`remote_content/<server>/…`). It isn't listed in `media_storage_providers`,
so Tuwunel stores nothing in it; remove it after the import.

Media in neither the store nor the bucket is skipped and counted in the
preflight warning. If the bucket holds none of the files missing from the
store, preflight refuses: that points to a wrong bucket, `base_path`,
endpoint or addressing style, not lost media.

Notes on the translated config:

- Synapse's `sse_customer_key` (SSE-C) becomes `kms`, base64-encoded. Despite
  the name, Tuwunel sends it as the SSE-C key, not an SSE-KMS key id. SSE-C
  needs HTTPS.
- Synapse's provider has no addressing option. If your store needs
  virtual-hosted requests, put the bucket in `endpoint`'s host name and set
  `use_vhost_request = true`.
- `storage_class`, `threadpool_size` and the checksum settings only affect
  uploads; they are written as comments.

Without S3 access from the importing host, copy the media back first, for
example:

```text
aws s3 sync s3://<bucket>/<prefix> <media_store_path>/
```

Repeat the sync right before cutover (and before each pre-copy), so files
Synapse moved to S3 meanwhile are there. A file in neither place still
refuses without `synapse_media`. Once you know it is lost, pass one more
config file, last, with `media_storage_providers: []`, and it is skipped.

Verify finds Synapse's files the same way. It compares its sample byte for
byte wherever each file sits, and reports an upload the import missed while
Synapse still holds it in either place.

Tested with MinIO (including TLS, SSE-C and virtual-hosted requests), both
through `synapse_media` and after an `aws s3 sync` copy-back. Not tested:
AWS S3 itself (its endpoints, SSE-KMS, bucket keys, IAM policies without
`s3:ListBucket`), and synapse-s3-storage-provider itself; its bucket layout
is taken from its source.

## SQLite

- `--synapse-db` is the path to the database file, as is or as
  `sqlite:<path>`. MAS's database is always PostgreSQL.
- Rehearse against a copy taken with `sqlite3 homeserver.db ".backup copy.db"`,
  which is consistent while Synapse runs. Don't copy the file directly.
- The import refuses while a `-wal` or `-journal` file beside the database
  holds changes, or a `-shm` file shows it open. A dry run on a live database
  only warns.
- Shadow import: shadow a `.backup` copy while Synapse runs, then run the
  delta on the real file after stopping Synapse.
- Rows that don't fit their column's type (text in a number column, text that
  isn't UTF-8) are skipped and listed in the report. PostgreSQL would have
  refused them.
- A killed import resumes with `--resume`, as on PostgreSQL. The rollback SQL
  applies with `sqlite3 homeserver.db < rollback.sql`.
- Tested back to Synapse 1.100's SQLite database.

## Synapse workers

With several event persisters (`stream_writers: events`), stop every worker
before the import. Tested with two event persisters: the import verifies with
no mismatches. A shadow's delta starts from the slowest event writer's
position, so it doesn't miss events a lagging writer persisted late, or a
room it created after the shadow.
