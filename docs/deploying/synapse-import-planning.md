# Synapse import: planning the cutover

Part of [Migrating from Synapse](migrating-from-synapse.md).

## Measured times

Measured on a 16-core test machine shared with other work (load 10 to 70),
against PostgreSQL on the same machine. Wall times varied 15 to 30% between
identical runs, and up to twice that between a busy and a quiet hour. Release
means the `release-debuginfo` profile (release optimisation with line-table
debug info); debug is the dev profile, several times slower, listed only
because the test suite runs on it. Each table says which version it measured.
"This version" is release build sha256
`8421f314d27a2d8aeebe652a28769210cffb39f02a1fd2b55765811357622949` and debug
build `78a87fed160bdd77e878a1d5862a36105c8550b17b801282c300ef745dd39ce4`,
both from commit `84ebe983b`; "the previous revision" is release
`b6c510c92baf737f…` from `502abca03`, which differs in how database errors
are worded and in one loop's form, not in what the import does.

Plain import, release build of an earlier version:

| Synapse database | Events | Rooms | Import | Peak memory | `--import-verify-only` |
|---|---|---|---|---|---|
| 1.0 GB | 33,947 | ~1,000 | 20 to 26 s | 330 to 410 MiB | 11 s, 270 MiB |
| 2.6 GB, one room of 20,000 members and 200,000 messages | 302,959 | 2,044 | 153 to 159 s (4 room workers), 175 s (1) | 3.1 to 3.9 GB (4), 2.9 GB (1) | 52 s, 900 MiB |

Shadow import, then a delta after live changes (messages, a new room,
devices, logouts, account changes), against a plain import of the same
database. Every row is this version, measured inside the full test suite
beside other stages (four release runs, three debug runs, at load 20 to 60;
the spread is mostly that load):

| | Plain import | Delta with `--import-verify-delta` (downtime) | Full `--import-verify-only` after |
|---|---|---|---|
| 1.0 GB database, release build | 10 to 38 s | 9 to 17 s | 14 to 32 s |
| 1.0 GB database, debug build | 55 to 131 s | 22 to 47 s | 122 to 268 s |
| Small database (a few hundred events), release build | 10 to 11 s | 7 to 8 s | 2 to 3 s |
| Small database, SQLite, live, release build | 11 to 12 s | 7 to 8 s | 1 to 2 s |
| Small database, debug build | 10 to 13 s | 3 to 5 s | 4 to 8 s |
| Small database, SQLite, live, debug build | 11 to 15 s | 3 to 4 s | 4 to 7 s |

Run alone, an earlier revision's release build took 12 s, 10 s and 18 to
23 s on the 1.0 GB database. The delta's scoped verify took 1.5 to 4.4 s
(release) against 14.4 to 30.9 s for the full one, and 19.5 to 42.3 s
against 121.4 to 266.0 s (debug). One of the 3 rooms it
entered holds nearly all of the database's notifications: those from before
the shadow are compared by who is listed at which event, through the by-room
index a shadow import keeps (a plain import doesn't write it), and only the
newer ones in full. A delta without `--import-verify` leaves all verifying to
a later `--import-verify-only`. The delta also ran beside a live Synapse with
MAS, and at 9.1 GB (below).

The current build trims the allocator during big rooms, which halves the
peak on the 2.6 GB database. Measured with it (release, four room workers;
the 2.6 and 4.7 GB rows on an earlier version in a quieter hour, the 9.1 GB
row on a later, still earlier version on a machine shared with other jobs,
so its time is an upper bound; event counts differ slightly as the test
databases were rebuilt):

| Synapse database | Events | Import | Peak memory | `--import-verify-only` |
|---|---|---|---|---|
| 1.0 GB, the previous revision | 34,154 | 8.3 to 8.5 s | 348 to 351 MiB | |
| 2.6 GB (as above) | 303,047 to 303,149 | 85 to 102 s | 2.4 to 2.5 GB | |
| 4.7 GB, one room of 20,000 members and 800,000 messages, 5,000 rooms | 987,047 | 279 to 370 s | 3.1 GB | 39 s, 1.6 GB |
| 9.1 GB, one room of 20,000 members and 2,000,000 messages, 11,067 rooms | 2,355,166 | 916 s | 3,374 MiB | 220 s, 4,958 MiB |

Over all four databases an event cost 0.39 ms (the slope of a least-squares
line; the shared machine's 9.1 GB point weighs most, so this leans high), so
time grows about linearly in events. Bytes per event differ between the test databases
(5.9 KB, then 3.2 KB per added event; 3.9 KB on average at 9.1 GB), so a
database's size predicts its event count only loosely: count its events
(`SELECT count(*) FROM events`) and allow about 0.4 ms each, roughly 42 to
52 minutes for a 25 GB database and 3.5 to 4.4 hours for 125 GB. Import
memory follows the largest room, not the database's size; `--import-verify-only`
memory grows with the database. Media copy time comes on top; see below.

On the 9.1 GB database a shadow import took 904 s, and a delta after 100 new
messages 62 s; its `--import-verify-delta` needed more than 5 GB, since it
re-checks every notification of a room it enters (here 1,000,006 in one
room). A live MAS delta on the small MAS database took 3 to 4 s (release,
an earlier version) and 18 to 27 s (debug, this version), its full verify
included.

Copying media reads and writes each file in 8 MiB parts: a 1 GiB upload adds
no measurable peak memory (before, about twice its size).

## Estimating from a rehearsal

A dry run (`--import-dry-run`) is the best estimate for your server. Its
length, plus `media_copy_estimate_secs`, is the plain import's downtime. The
dry run reads only the first 256 MiB of media and times that, so the
estimate is the media store's read speed applied to all of `media_bytes`;
writing the copy adds to it. `--import-verify` at the cutover is a second
full pass inside the downtime: on a large server, import without it, copy
Tuwunel's database before starting Tuwunel, and run `--import-verify-only` on
the copy while Tuwunel serves.

Against a live database the dry run reads one consistent read-only snapshot,
which holds back PostgreSQL's vacuum for as long as the run lasts; prefer a
copy for very large databases.

Rooms are imported side by side, four at a time by default, each on two more
connections to Synapse's database. `--import-room-workers N` (1 to 64)
changes that; more helps a server with many rooms when PostgreSQL and the
disk have spare capacity. One room's import is never split, so the largest
room sets the floor. Leave PostgreSQL's `max_connections` room for it: an
import that runs out stops with `Cannot connect to the database: FATAL
53300: sorry, too many clients already`. Database errors name PostgreSQL's
severity, SQLSTATE code and message, as its own log does.

PostgreSQL in Docker gets a 64 MB `/dev/shm` by default. A parallel query
over a big room can outgrow it, and the import's query then fails with
`could not resize shared memory segment ... No space left on device`. Give
the container more (`--shm-size=1g`, or `shm_size` in compose), or turn
parallel queries off for the import (`ALTER DATABASE synapse SET
max_parallel_workers_per_gather = 0`; the tests did this).

## Media

Media can be copied ahead, while Synapse still runs, into the database the
import will use:

```text
tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
  --synapse-db postgresql://synapse@localhost/synapse --import-media-only
```

Run it as often as you like; each run copies only files not yet there. At
cutover the import (or delta) then copies only media uploaded since, and
removes copies of media Synapse has quarantined or deleted in the meantime.
A shadow import counts as a pre-sync.

### Media in S3

With `media_storage_providers` (synapse-s3-storage-provider and the like),
Synapse may have deleted its local copies. Preflight checks every local media
file: if all are still under `media_store_path`, the import reads them there
and only warns. If some are missing, it reads them from S3 itself when
Tuwunel has a storage provider named `synapse_media` for Synapse's bucket,
and refuses otherwise. `--translate-synapse-config` writes that provider
from Synapse's S3 provider config:

```toml
[global.storage_provider.synapse_media.s3]
bucket = "<bucket>"
endpoint = "<endpoint_url, for S3-compatible stores>"
key = "<access_key_id>"
secret = "<secret_access_key>"
base_path = "<prefix, without its trailing />"
```

It keeps Synapse's layout (`local_content/ab/cd/…`, `remote_content/<server>/…`),
so it reads the bucket as Synapse's provider wrote it. It isn't listed in
`media_storage_providers`, so Tuwunel stores nothing in it; remove it after
the import. Media neither in the store nor in the bucket is skipped and
counted in the preflight warning. If the bucket holds none of the files
missing from the store, preflight refuses instead: that is a wrong bucket,
`base_path`, endpoint or addressing style, not lost media.

Synapse's provider passes `sse_customer_key` (SSE-C) to boto3 as is; the
translation writes it base64-encoded as `kms`, which Tuwunel sends as the
SSE-C key (despite the name, not an SSE-KMS key id). SSE-C needs HTTPS. The
provider has no addressing option, so boto3 chose; if the store needs
virtual-hosted requests, put the bucket in `endpoint`'s host name and set
`use_vhost_request = true`. `storage_class`, `threadpool_size` and the checksum
settings only matter for uploads and get a comment.

Without S3 access from the importing host, copy the media back first, for
example:

```text
aws s3 sync s3://<bucket>/<prefix> <media_store_path>/
```

Repeat the sync right before the cutover (and before each pre-sync), so files
Synapse moved to S3 meanwhile are there. A file that is in neither place still
refuses without `synapse_media`; once you know it is lost, pass one more config
file, last, with `media_storage_providers: []`, and it is skipped.

The fixture tests both on MinIO holding the media store's tree, with the
local copies deleted: the import refuses, then imports every file through
`synapse_media`, with virtual-hosted requests, from a TLS MinIO whose objects
are stored with SSE-C, and again after an `aws s3 sync` copy-back. AWS itself
(its endpoints, SSE-KMS, bucket keys, IAM policies without `s3:ListBucket`)
is untested. Verify finds Synapse's files the same way: it compares its sample
byte for byte wherever each file sits, and reports an upload the import
missed while Synapse still holds it in either place. synapse-s3-storage-provider itself isn't run there; its layout
(the key is the path below the media store, after the prefix) is taken from
its source.

## SQLite

- `--synapse-db` is the path to the database file, as it is or as
  `sqlite:<path>`. MAS's database is always PostgreSQL.
- Rehearse against a copy taken with `sqlite3 homeserver.db ".backup copy.db"`,
  which is consistent while Synapse runs; don't copy the file.
- The import refuses while a `-wal` or `-journal` file beside the database
  holds changes, or a `-shm` file shows it open. A dry run beside a live
  database warns.
- Shadow import: shadow a `.backup` copy while Synapse runs, then run the
  delta on the real file after stopping Synapse.
- Rows SQLite holds that don't fit their column's type (text in a number
  column, text that isn't UTF-8) are skipped and named in the report;
  PostgreSQL would have refused them.
- A killed import resumes on SQLite as on PostgreSQL (`--resume`), and the
  rollback SQL applies with `sqlite3 homeserver.db < rollback.sql`; both are
  tested. Synapse 1.100's SQLite database imports and verifies too.

## Synapse workers

With several event persisters (`stream_writers: events`), stop every worker
before the import. Tested with two event persisters: the import verifies with
no mismatches, and a shadow's delta starts from the lowest event writer's
position, so events a lagging writer persisted late aren't skipped, nor a
room it created after the shadow.
