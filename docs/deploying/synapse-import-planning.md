# Synapse import: planning the cutover

Part of [Migrating from Synapse](migrating-from-synapse.md).

## Measured times

Measured on a 16-core test machine shared with other work (load 50 to 70),
against PostgreSQL on the same machine. Wall times varied 15 to 30% between
identical runs.

Plain import, release build (`release-debuginfo`) of an earlier version:

| Synapse database | Events | Rooms | Import | Peak memory | `--import-verify-only` |
|---|---|---|---|---|---|
| 1.0 GB | 33,947 | ~1,000 | 20 to 26 s | 330 to 410 MiB | 11 s, 270 MiB |
| 2.6 GB, one room of 20,000 members and 200,000 messages | 302,959 | 2,044 | 153 to 159 s (4 room workers), 175 s (1) | 3.1 to 3.9 GB (4), 2.9 GB (1) | 52 s, 900 MiB |

Shadow import, then a delta after live changes (messages, a new room,
devices, logouts, account changes), against a plain import of the same
database:

| | Plain import | Delta with `--import-verify-delta` (downtime) | Full `--import-verify-only` after |
|---|---|---|---|
| 1.0 GB database, release build | 13 s | 9 s | 16 to 17 s |
| 1.0 GB database, debug build | 48 s | 21 s | 124 to 134 s |
| Small database (a few hundred events), debug build | 7 s | 2 s | 4 s |
| Small database, SQLite, debug build | 8 s | 3 s | 4 s |

The delta's scoped verify took 1.4 s (release; 19.9 s debug) against
16.7 s (132.6 s) for the full one. One of the 3 rooms it entered holds
980,980 of the 982,729 notifications: those from before the shadow are
compared by who is listed at which event, through the by-room index a
shadow import keeps (a plain import doesn't write it), and only the newer
ones in full. A delta without `--import-verify` leaves all verifying to a
later `--import-verify-only`. The delta also ran, untimed, beside a live
Synapse with MAS; none ran at 2.6 GB.

The current build trims the allocator during big rooms, which halves the
peak on the 2.6 GB database. Measured with it (a quieter hour, release
optimisation with line-table debug info, four room workers; event counts
differ slightly as the test databases were rebuilt):

| Synapse database | Events | Import | Peak memory | `--import-verify-only` |
|---|---|---|---|---|
| 1.0 GB | 34,035 to 34,154 | 5 to 8 s | 300 to 350 MiB | |
| 2.6 GB (as above) | 303,047 to 303,149 | 85 to 102 s | 2.4 to 2.5 GB | |
| 4.7 GB, one room of 20,000 members and 800,000 messages, 5,000 rooms | 987,047 | 279 to 370 s | 3.1 GB | 39 s, 1.6 GB |

From 2.6 to 4.7 GB each added event cost 0.26 to 0.39 ms (0.36 ms from 1.0
to 2.6 GB), so time grows about linearly in events. Bytes per event differ
between the test databases (5.9 KB, then 3.2 KB per added event), so a
database's size predicts its event count only loosely: count its events
(`SELECT count(*) FROM events`) and allow about 0.4 ms each, roughly 30 to
50 minutes for a 25 GB database and 2.3 to 4.2 hours for 125 GB. Memory
follows the largest room, not the database's size. Media copy time comes on
top; see below.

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
position, so events a lagging writer persisted late aren't skipped.

## Docker

The published images are built with the default feature set, which doesn't
include `synapse_import`. Only the one-shot import run needs it. Afterwards,
serve with the normal image of the same Tuwunel version.

Build an image with the feature in one of two ways:

- From the repository's bake files, the default features plus the import:
  `feat_set=default cargo_features_always=direct_tls,synapse_import
  cargo_profile=release docker/bake.sh docker`. The resulting tag still
  says `default`, so retag it. See
  [docker/README.md](https://github.com/matrix-construct/tuwunel/tree/main/docker)
  for the builder setup. Don't use `feat_set=all`: it also turns on
  development features (`tokio_console`, `perf_measurements`,
  `jemalloc_prof`).
- Or build with `cargo build --release --features synapse_import` and copy
  `target/release/tuwunel` into an image of the build host's distribution.
  The binary links glibc, libstdc++ and liburing (for `io_uring`), so
  install `liburing2` in the image too. Use `ENTRYPOINT ["tuwunel"]`, as
  the published image does.

Every step runs in the image, with Synapse's data directory mounted where
Synapse's container had it. The Synapse image keeps `homeserver.yaml`, the
signing key and the media store under `/data`, so `homeserver.yaml`'s paths
stay valid. First translate the config:

```text
docker run --rm -v /srv/synapse:/data:ro -v ./tuwunel:/out <image> \
  --import-synapse /data/homeserver.yaml --translate-synapse-config /out/tuwunel.toml
```

Edit it as [Configuration](synapse-import-config.md) says, and add
`address = ["0.0.0.0"]`. A Synapse listener without `bind_addresses` listened
on every interface, but Tuwunel listens on loopback only unless `address` is
set, and the translation adds a comment saying so. Then import into the
database volume, on Synapse's Docker network:

```text
docker run --rm --network <synapse's network> \
  -v tuwunel-db:/var/lib/tuwunel -v ./tuwunel/tuwunel.toml:/etc/tuwunel.toml:ro \
  -v /srv/synapse:/data:ro \
  -e TUWUNEL_SYNAPSE_DB=postgresql://synapse:<password>@<postgres host>/synapse \
  <image> -c /etc/tuwunel.toml --import-synapse /data/homeserver.yaml \
  --import-report /var/lib/tuwunel/report.json --import-verify
```

The import logs `Config parameter "synapse_db" is unknown`: Tuwunel reads
every `TUWUNEL_*` variable as config too, and this warning is harmless. Where
the paths in `homeserver.yaml` aren't valid in the container, add
`--import-synapse /import-paths.yaml` (mounted) with the corrected paths (see
[Synapse config files](synapse-import-config.md#synapse-config-files)).

Serve from the same volume, with the same config, on the published image of
that Tuwunel version:

```text
docker run -d --network <network> -v tuwunel-db:/var/lib/tuwunel \
  -v ./tuwunel/tuwunel.toml:/etc/tuwunel.toml:ro -v /srv/synapse:/data:ro \
  -p 8008:8008 <image> -c /etc/tuwunel.toml
```

`/data` is still mounted because `signing_key_path` names Synapse's key
file, which Tuwunel reads on every start. The first start saves the key in
the database, so after that you can remove `signing_key_path` and the
mount.

The test harness runs this recipe end to end against a fixture
(`fixtures/docker/import-docker.sh` in the migration harness): the import
from an image built with `--features synapse_import`, serving from an image
of the same commit without it, and the account, room, media and user-data
client checks against the served container.

## matrix-docker-ansible-deploy

The playbook has no Synapse-to-Tuwunel migration command yet. Its Tuwunel
docs say switching implementations means starting over. The steps below
use the playbook's defaults as of its `master` branch in November 2026
(`roles/custom/matrix-synapse`, `roles/custom/matrix-tuwunel`, the
`postgres` role): data under `/matrix`, containers `matrix-postgres`,
`matrix-synapse` and `matrix-tuwunel`, and Synapse reaching Postgres over
its Unix socket. Check them against your host first (`docker inspect
matrix-synapse`, `/matrix/synapse/config/homeserver.yaml`).

| | Host path | In Synapse's container | In Tuwunel's container |
|---|---|---|---|
| Synapse config, signing key (`matrix.<domain>.signing.key`) | `/matrix/synapse/config` | `/data` (read-only) | |
| Media store | `/matrix/synapse/storage/media-store` | `/matrix-media-store-parent/media-store` | |
| Postgres socket | `/matrix/postgres/run` | `/run-postgres` | |
| Tuwunel config | `/matrix/tuwunel/config` | | `/etc/tuwunel` (read-only) |
| Tuwunel database | `/matrix/tuwunel/data` | | `/var/lib/tuwunel` |

1. Build the image above. The import only needs it for one run.
2. Translate the config with Synapse's mounts:
   `docker run --rm --user <matrix uid>:<gid> -v /matrix/synapse/config:/data:ro
   -v /tmp/tuwunel-import:/out <image> --import-synapse /data/homeserver.yaml
   --translate-synapse-config /out/translated.toml`. Carry what it found into
   the playbook's variables:
   - `matrix_tuwunel_config_identity_providers` for each identity provider;
   - `matrix_tuwunel_environment_variables_extension` for settings the role
     has no variable for, such as `TUWUNEL_IMPORTED_BCRYPT_PEPPER=<pepper>`,
     `TUWUNEL_TRUSTED_SERVERS=[...]`, and the `bundle_*` settings under
     [Settings that keep Synapse's behaviour](synapse-import-config.md#settings-that-keep-synapses-behaviour).
   The role's `tuwunel.toml` has no `signing_key_path`. It doesn't need one:
   the import saves Synapse's key in the database.
3. Rehearse with `--import-dry-run` against a copy of the database
   (`pg_dump`), while Synapse still runs.
4. At cutover, stop `matrix-synapse` (and workers, MAS). Then run the import
   as a one-shot container with Synapse's mounts and the Tuwunel data
   directory:

   ```text
   docker run --rm --user <matrix uid>:<gid> --cap-drop=ALL --read-only --tmpfs /tmp \
     --mount type=bind,src=/matrix/synapse/config,dst=/data,ro \
     --mount type=bind,src=/matrix/synapse/storage,dst=/matrix-media-store-parent,ro \
     --mount type=bind,src=/matrix/postgres/run,dst=/run-postgres \
     --mount type=bind,src=/matrix/tuwunel/data,dst=/var/lib/tuwunel \
     --mount type=bind,src=/tmp/tuwunel-import,dst=/out,ro \
     -e TUWUNEL_SYNAPSE_DB="host=/run-postgres dbname=synapse user=synapse password=<password>" \
     <image> -c /out/translated.toml --import-synapse /data/homeserver.yaml \
     --import-report /var/lib/tuwunel/report.json --import-verify
   ```

   The password is the `password` under `database.args` in Synapse's
   `homeserver.yaml`. No `--network` is needed: the socket is mounted.
5. Switch the playbook to Tuwunel (`matrix_homeserver_implementation:
   tuwunel`) and run it. Its `matrix-tuwunel` container starts on the
   imported database.
6. Keep Synapse's data directories and database until you are satisfied.

The migration harness rehearses steps 2 to 5 locally with the units' flags,
mounts and names (`fixtures/mdad/rehearse.sh`), not a playbook run: Ansible,
Traefik and the playbook's own templating weren't involved.
