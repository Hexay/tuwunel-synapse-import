# Synapse import: Docker and matrix-docker-ansible-deploy

Part of [Migrating from Synapse](migrating-from-synapse.md).

## Docker

Use `ghcr.io/hexay/tuwunel-synapse-import:latest` for the import **and** for
serving afterwards. It is Tuwunel's default build plus `synapse_import`, and a
drop-in for the official image: same entrypoint, ports and paths.

> **Don't serve with the official `jevolk/tuwunel` or
> `ghcr.io/matrix-construct/tuwunel` image** until the importer is merged
> upstream. It can't check imported Synapse passwords: existing sessions keep
> working, but every password login fails until the user resets their
> password. It also lacks the import's other runtime support, such as the
> bridge backlog. If you already switched, switch back: passwords work again
> without a reset, except for users who already reset theirs.

To build the image yourself, from this repository:

```text
docker build -f docker/Dockerfile.synapse-import -t tuwunel-synapse-import .
```

Other ways to build it:

- With the repository's bake files, using the default features plus the
  import:

  ```text
  feat_set=default cargo_features_always=direct_tls,synapse_import \
    cargo_profile=release docker/bake.sh docker
  ```

  The resulting tag still says `default`, so retag it. See
  [docker/README.md](https://github.com/matrix-construct/tuwunel/tree/main/docker)
  for the builder setup. Don't use `feat_set=all`: it also turns on
  development features (`tokio_console`, `perf_measurements`,
  `jemalloc_prof`).
- Or run `cargo build --release --features synapse_import` and copy
  `target/release/tuwunel` into an image based on the build host's
  distribution. The binary links glibc, libstdc++ and liburing, so install
  `liburing2` in the image as well. Use `ENTRYPOINT ["tuwunel"]`, like the
  published image.

Run every step in this image, with Synapse's data directory mounted where
Synapse's container had it. The Synapse image keeps `homeserver.yaml`, the
signing key and the media store under `/data`, so the paths in
`homeserver.yaml` stay valid.

1. Translate the config:

   ```text
   docker run --rm -v /srv/synapse:/data:ro -v ./tuwunel:/out <image> \
     --import-synapse /data/homeserver.yaml --translate-synapse-config /out/tuwunel.toml
   ```

2. Edit it as described in [Configuration](synapse-import-config.md), and
   add `address = ["0.0.0.0"]`. Tuwunel listens on loopback only unless
   `address` is set. The translated file has a comment about this when a
   Synapse listener had no `bind_addresses`.

3. Import into the database volume, on Synapse's Docker network:

   ```text
   docker run --rm --network <synapse's network> \
     -v tuwunel-db:/var/lib/tuwunel -v ./tuwunel/tuwunel.toml:/etc/tuwunel.toml:ro \
     -v /srv/synapse:/data:ro \
     -e TUWUNEL_SYNAPSE_DB=postgresql://synapse:<password>@<postgres host>/synapse \
     <image> -c /etc/tuwunel.toml --import-synapse /data/homeserver.yaml \
     --import-report /var/lib/tuwunel/report.json --import-verify
   ```

   Tuwunel also reads every `TUWUNEL_*` variable as config, so the import
   logs `Config parameter "synapse_db" is unknown`. The warning is
   harmless, but it becomes an error if you set
   `error_on_unknown_opts = true`; pass `--synapse-db` instead in that case.

   If the paths in `homeserver.yaml` aren't valid in the container, mount a
   file with the corrected paths and add a second
   `--import-synapse /import-paths.yaml` (see
   [Synapse config files](synapse-import-config.md#synapse-config-files)).

4. Serve from the same volume and config, with the same image:

   ```text
   docker run -d --network <network> -v tuwunel-db:/var/lib/tuwunel \
     -v ./tuwunel/tuwunel.toml:/etc/tuwunel.toml:ro -v /srv/synapse:/data:ro \
     -p 8008:8008 <image> -c /etc/tuwunel.toml
   ```

   `/data` stays mounted because `signing_key_path` points at Synapse's key
   file, which Tuwunel reads on every start. The first start saves the key
   in the database. After that you can remove `signing_key_path` and the
   mount.

This recipe has been tested end to end with builds of this repository:
import, serve, then check accounts, rooms, media and user data from a client.

## matrix-docker-ansible-deploy

The playbook has no Synapse-to-Tuwunel migration of its own. Its Tuwunel
docs say that switching implementations means starting over. The steps
below do the migration by hand.

> **Untested on a real playbook host.** The steps follow the playbook's
> defaults (its `master` branch, November 2026), and have only been
> rehearsed with the same container flags, mounts and names on a plain
> Docker host, without Ansible, Traefik or the playbook's templates. Check
> every path and name against your host first (`docker inspect
> matrix-synapse`, `/matrix/synapse/config/homeserver.yaml`).

The defaults: data under `/matrix`; containers `matrix-postgres`,
`matrix-synapse` and `matrix-tuwunel`; Synapse reaches Postgres over its
Unix socket.

| | Host path | In Synapse's container | In Tuwunel's container |
|---|---|---|---|
| Synapse config, signing key (`matrix.<domain>.signing.key`) | `/matrix/synapse/config` | `/data` (read-only) | |
| Media store | `/matrix/synapse/storage/media-store` | `/matrix-media-store-parent/media-store` | |
| Postgres socket | `/matrix/postgres/run` | `/run-postgres` | |
| Tuwunel config | `/matrix/tuwunel/config` | | `/etc/tuwunel` (read-only) |
| Tuwunel database | `/matrix/tuwunel/data` | | `/var/lib/tuwunel` |

1. Use the image described [above](#docker), for the import and afterwards.
2. Translate the config with Synapse's mounts:

   ```text
   docker run --rm --user <matrix uid>:<gid> -v /matrix/synapse/config:/data:ro \
     -v /tmp/tuwunel-import:/out <image> --import-synapse /data/homeserver.yaml \
     --translate-synapse-config /out/translated.toml
   ```

   Carry the results into the playbook's variables:
   - `matrix_tuwunel_config_identity_providers` for each identity provider.
   - `matrix_tuwunel_environment_variables_extension` for settings the role
     has no variable for, such as `TUWUNEL_IMPORTED_BCRYPT_PEPPER=<pepper>`,
     `TUWUNEL_TRUSTED_SERVERS=[...]`, and the `bundle_*` settings under
     [Settings that keep Synapse's behaviour](synapse-import-config.md#settings-that-keep-synapses-behaviour).

   The role's `tuwunel.toml` has no `signing_key_path`, and doesn't need
   one: the import saves Synapse's key in the database.
3. Rehearse with `--import-dry-run` against a copy of the database
   (`pg_dump`) while Synapse is still running.
4. At cutover, stop `matrix-synapse` (and any workers and MAS). Then run the
   import as a one-time container with Synapse's mounts and the Tuwunel data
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

   The password is `database.args.password` in Synapse's `homeserver.yaml`.
   No `--network` is needed, because the socket is mounted.
5. Switch the playbook to Tuwunel (`matrix_homeserver_implementation:
   tuwunel`), point it at this image instead of the official one, and run it:

   ```yaml
   matrix_tuwunel_container_image: ghcr.io/hexay/tuwunel-synapse-import:latest
   ```

   The `matrix-tuwunel` container starts on the imported database.
6. Keep Synapse's data directories and database until you are sure you
   won't [roll back](rolling-back-to-synapse.md).
