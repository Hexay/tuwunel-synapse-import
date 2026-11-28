# Synapse import: planning the cutover

Part of [Migrating from Synapse](migrating-from-synapse.md).

## Measured times

Measured on a 16-core test machine shared with other work (load 50 to 70),
against PostgreSQL on the same machine. Wall times varied 15 to 30% between
identical runs.

Release build (`release-debuginfo` profile), plain import:

| Synapse database | Events | Rooms | Import | Peak memory | `--import-verify-only` |
|---|---|---|---|---|---|
| 1.0 GB | 33,947 | ~1,000 | 20 to 26 s | 330 to 410 MiB | 11 s, 270 MiB |
| 2.6 GB, one room of 20,000 members and 200,000 messages | 302,959 | 2,044 | 153 to 159 s (4 room workers), 175 s (1) | 3.1 to 3.9 GB (4), 2.9 GB (1) | 52 s, 900 MiB |

Debug build, the 1.0 GB database after a shadow import and live changes
(messages, a new room, devices, logouts, account changes):

| | Plain import | Shadow (Synapse running) | Delta (downtime) | Verify after |
|---|---|---|---|---|
| 1.0 GB database | 48 to 79 s | 57 s | 8 to 9 s | 38 to 45 s |
| Small database (a few hundred events) | 8 s | 9 s | 5 to 6 s | 6 s |

About 4.5 s of the 8 to 9 s delta is its own work; the rest is start-up,
preflight and database shutdown, which any run pays. With a release build
on the 1.0 GB database the full import took 9 s, the delta with
`--import-verify-delta` 5 s (0.3 s of it verifying the 3 rooms it entered),
and a full `--import-verify-only` 3 s. The delta was not
measured on the 2.6 GB database, on SQLite, or with MAS.

Later measurements (same machine, a quieter hour, release build with the
allocator trimmed during big rooms; four room workers):

| Synapse database | Events | Import | Peak memory | `--import-verify-only` |
|---|---|---|---|---|
| 1.0 GB | 34,035 | 5 to 6 s | 310 to 350 MiB | |
| 2.6 GB (as above) | 303,047 | 102 s | 2.4 GB | |
| 4.7 GB, one room of 20,000 members and 800,000 messages, 5,000 rooms | 987,047 | 279 to 370 s | 3.1 GB | 39 s, 1.6 GB |

From 2.6 to 4.7 GB each added event cost 0.26 to 0.39 ms (0.36 ms from 1.0
to 2.6 GB), so time grows about linearly in events. Bytes per event differ
between the test databases (5.9 KB, then 3.2 KB per added event), so a
database's size predicts its event count only loosely: count its events
(`SELECT count(*) FROM events`) and allow about 0.4 ms each, roughly 30 to
50 minutes for a 25 GB database and 2.3 to 4.2 hours for 125 GB. Memory
follows the largest room, not the database's size. Media copy time comes on
top; see below.

Copying media reads and writes each file in 8 MiB parts, so a large upload
doesn't add its size to the import's memory (a 1 GiB file: no measurable
change in peak memory; before, about twice its size).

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
room sets the floor. Leave PostgreSQL's `max_connections` room for it.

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
Synapse may have deleted its local copies, and the import reads only
`media_store_path`, so it refuses. Copy the media back first, for example:

```text
aws s3 sync s3://<bucket>/ <media_store_path>/
```

then pass one more config file, last, with `media_storage_providers: []`.
Repeat the sync right before the cutover (and before each pre-sync), so files
Synapse moved to S3 meanwhile are there. An operator whose Synapse never
deleted local copies still passes `media_storage_providers: []`.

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
position, so events a lagging writer persisted late aren't skipped.

## Docker

The published images are built with the default feature set, which doesn't
include `synapse_import`. Build an image that does, and serve from it
afterwards too: the import relies on core changes (Synapse key files, bcrypt
passwords, refresh tokens, pagination tokens) that are in the same build.

- From the repository's bake files: the `all` feature set includes
  `synapse_import` (`docker/bake.hcl`), for example
  `cargo_profile=release feat_set=all docker/bake.sh install`. See
  [docker/README.md](https://github.com/matrix-construct/tuwunel/tree/main/docker) for the builder setup.
- Or build the binary with `cargo build --release --features synapse_import`
  and copy it into an image whose C library matches the build host's.

Run the import as a one-shot container with Tuwunel's database volume,
Synapse's config, key and media mounted, and Synapse's database reachable:

```text
docker run --rm --network <synapse's network> \
  -v tuwunel-db:/var/lib/tuwunel -v ./tuwunel.toml:/etc/tuwunel.toml:ro \
  -v /srv/synapse:/data:ro -v ./import-paths.yaml:/import-paths.yaml:ro \
  -e TUWUNEL_SYNAPSE_DB=postgresql://synapse:<password>@postgres/synapse \
  <image> -c /etc/tuwunel.toml \
  --import-synapse /data/homeserver.yaml --import-synapse /import-paths.yaml \
  --import-report /var/lib/tuwunel/report.json --import-verify
```

Synapse's image keeps its config, key and media under `/data`, so mounting
its data directory at `/data` keeps `homeserver.yaml`'s paths valid; where
they differ, `import-paths.yaml` overrides them (see
[Synapse config files](synapse-import-config.md#synapse-config-files)). Add
`--entrypoint tuwunel` if the image's entrypoint is something else. The test
harness runs the binary directly; this recipe hasn't been run as written.

## matrix-docker-ansible-deploy

The playbook has no Synapse-to-Tuwunel migration command yet; its Tuwunel
docs say switching implementations means starting over. By hand:

1. Build the image above and set the playbook's Tuwunel image to it.
2. Rehearse with a dry run against a `pg_dump` of the `synapse` database,
   from a container on the playbook's network, with Synapse's config
   directory, signing key and media store mounted as Synapse's container
   sees them.
3. At cutover: stop the Synapse service (and workers, MAS), run the import
   into the Tuwunel role's data volume, then switch the playbook's homeserver
   to Tuwunel and run it.
4. Keep Synapse's data directories and database until you are satisfied.

Container names, networks and paths depend on the playbook version; read
them from your host. None of this has been run against a playbook host.
