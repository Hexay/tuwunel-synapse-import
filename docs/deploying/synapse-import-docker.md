# Synapse import: Docker and matrix-docker-ansible-deploy

Part of [Migrating from Synapse](migrating-from-synapse.md).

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
