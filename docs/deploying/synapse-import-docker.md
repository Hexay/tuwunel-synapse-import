# Synapse import: Docker and matrix-docker-ansible-deploy

Part of [Migrating from Synapse](migrating-from-synapse.md).

## Docker

Use `ghcr.io/hexay/tuwunel-synapse-import:latest` for the import, and
preferably for serving afterwards. It is Tuwunel's default build plus
`synapse_import`, and a drop-in for the official image: same entrypoint, ports
and paths. To build it yourself, see [below](#building-the-image-yourself).

Pick the section that matches where Synapse runs now:

- [Synapse installed on the host](#synapse-on-the-host) (Debian package, pip)
- [Synapse in Docker](#synapse-in-docker)
- [matrix-docker-ansible-deploy](#matrix-docker-ansible-deploy)

### Synapse on the host

For moving from a Synapse installed without Docker to Tuwunel in Docker. Two
choices keep the existing setup working unchanged:

- **Synapse's folders are mounted at the same paths** as on the host, so every
  path in `homeserver.yaml` stays valid.
- **The containers use the host's network** (`--network host`, Linux only), so
  `localhost` still reaches PostgreSQL and any bridges.

The commands use the Debian package's paths. For another install, mount the
folders that hold your `homeserver.yaml`, signing key and media store instead.
If `homeserver.yaml` lists `app_service_config_files`, mount those files'
folders the same way in steps 1 and 4, for example
`-v /etc/mautrix-whatsapp:/etc/mautrix-whatsapp:ro`.

1. Translate the config. `./tuwunel` will hold the new config and the report:

   ```text
   mkdir -p tuwunel
   docker run --rm \
     -v /etc/matrix-synapse:/etc/matrix-synapse:ro \
     -v /var/lib/matrix-synapse:/var/lib/matrix-synapse:ro \
     -v ./tuwunel:/out \
     ghcr.io/hexay/tuwunel-synapse-import:latest \
     --import-synapse /etc/matrix-synapse/homeserver.yaml \
     --import-synapse /etc/matrix-synapse/conf.d \
     --translate-synapse-config /out/tuwunel.toml
   ```

   Leave out the `conf.d` line if you have no such folder.

2. Read `tuwunel/tuwunel.toml` (with `sudo`, as root owns it) and edit it as
   described in [Configuration](synapse-import-config.md). Keep
   `database_path`, `port` and `address` as they are.

3. Find the database address for the next step. It comes from `database` in
   Synapse's config:

   | Synapse's database | `TUWUNEL_SYNAPSE_DB` |
   |---|---|
   | PostgreSQL | `postgresql://<user>:<password>@localhost/<dbname>` |
   | SQLite | `/var/lib/matrix-synapse/homeserver.db` |

   Percent-encode special characters in the password (`@` is `%40`). If
   Synapse connects without a password, PostgreSQL is checking the system
   user, which doesn't work from the container. Give the role a password with
   `sudo -u postgres psql -c '\password <user>'` and use that.

4. Rehearse while Synapse is running. This imports into a throwaway database:

   ```text
   docker run --rm --network host \
     -v /etc/matrix-synapse:/etc/matrix-synapse:ro \
     -v /var/lib/matrix-synapse:/var/lib/matrix-synapse:ro \
     -v tuwunel-db:/var/lib/tuwunel -v ./tuwunel:/out \
     -e TUWUNEL_SYNAPSE_DB='<address from step 3>' \
     ghcr.io/hexay/tuwunel-synapse-import:latest -c /out/tuwunel.toml \
     --import-synapse /etc/matrix-synapse/homeserver.yaml \
     --import-synapse /etc/matrix-synapse/conf.d \
     --import-report /out/report.json --import-verify --import-dry-run
   ```

   Go through `tuwunel/report.json` as described in
   [Rehearse](migrating-from-synapse.md#2-rehearse). With SQLite, rehearse on
   a `.backup` copy.

5. Stop Synapse, and keep it from starting again at boot:

   ```text
   sudo systemctl disable --now matrix-synapse
   ```

6. Run the command from step 4 again without `--import-dry-run`. Go on only
   if it finishes without an `Error:` line. If it refuses, the message says
   what to fix.

7. Start Tuwunel:

   ```text
   docker run -d --name tuwunel --restart unless-stopped \
     --network host --stop-timeout 1800 \
     -v /etc/matrix-synapse:/etc/matrix-synapse:ro \
     -v tuwunel-db:/var/lib/tuwunel \
     -v ./tuwunel/tuwunel.toml:/etc/tuwunel.toml:ro \
     -e TUWUNEL_CONFIG=/etc/tuwunel.toml \
     ghcr.io/hexay/tuwunel-synapse-import:latest
   ```

   Tuwunel listens on the address and port Synapse had, so the reverse proxy
   needs no change.

These messages are harmless here:

- `You are detected using Docker with a loopback/localhost listening address`:
  with the host's network, `localhost` is what the reverse proxy connects to.
- `Config parameter "synapse_db" is unknown`: see
  [below](#synapse-in-docker).

To use a Docker network instead, set `address = ["0.0.0.0"]` and publish the
port with `-p 127.0.0.1:8008:8008`. `localhost` then means the container
itself, so bridges, LDAP and mail servers on the host need another address.

### Synapse in Docker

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
     -e TUWUNEL_CONFIG=/etc/tuwunel.toml --stop-timeout 1800 \
     -p 8008:8008 <image>
   ```

   `/data` stays mounted because `signing_key_path` points at Synapse's key
   file, which Tuwunel reads on every start. The first start saves the key
   in the database. After that you can remove `signing_key_path` and the
   mount.

   Set the config with `TUWUNEL_CONFIG`, not `-c`: the image's health check
   reads only the variable, and reports the container as unhealthy without it.

### Building the image yourself

From this repository:

```text
docker build -f docker/Dockerfile.synapse-import -t tuwunel-synapse-import .
```

Other ways to build it:

- With the repository's bake files:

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

## Serving with the official image

The official `jevolk/tuwunel:main` image can serve an imported database.
Don't use v2.1.1 (`latest`) or older: they refuse all Synapse passwords.
Until upstream has the rest of the import's support, these differ from this
repository's image:

| Imported data | On the official `main` image |
|---|---|
| Synapse passwords | Work |
| MAS passwords hashed with a `secret` | Refused until the user resets the password |
| Sessions that use refresh tokens | Logged out once their access token expires |
| Rooms of version 1 or 2 | Unusable: most history is missing and sending fails |
| Events waiting for a bridge | Not delivered |

If Synapse had a password `pepper`, the official image reads it only here:

```toml
[global.authentication]
imported_bcrypt_pepper = "<Synapse's password_config.pepper>"
```

Configs translated by v2.1.0-synapse.2 or older have that line under
`[global]`. Move it, or logins with imported passwords fail.

You can switch back to this repository's image: it accepts the remaining
imported passwords and refresh tokens, and shows the old rooms in full again.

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
     has no variable for, such as
     `TUWUNEL_AUTHENTICATION__IMPORTED_BCRYPT_PEPPER=<pepper>`,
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
