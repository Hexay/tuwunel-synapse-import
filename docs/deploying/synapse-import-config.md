# Synapse import: configuration

Part of [Migrating from Synapse](migrating-from-synapse.md).

## Synapse config files

Pass `--import-synapse` once for each `-c` that Synapse runs with, in the same
order. Each one is a file, or a directory whose `*.yaml` files are read in name
order. Files merge as in Synapse: a later file's top-level keys replace earlier
ones whole. The Debian package needs:

```
--import-synapse /etc/matrix-synapse/homeserver.yaml
--import-synapse /etc/matrix-synapse/conf.d
```

Worker configs (any file with `worker_app` or `worker_name`) are left out with
a warning. The exception is a media worker (`synapse.app.media_repository`,
`enable_media_repo: true`, or the worker that
`media_instance_running_background_jobs` names): its `media_store_path` is
used. The import refuses two media workers with different stores, and a main
process that still serves media from a different store. Any other setting that
only a worker had must be in the main config.

To override a setting for the import only, pass one more file last. Use it
when the import runs where paths differ from Synapse's, such as a container's
`/data` or a copied media store:

```yaml
media_store_path: /srv/synapse-media
signing_key_path: /srv/synapse/example.org.signing.key
app_service_config_files: [/srv/synapse/bridges/whatsapp.yaml]
```

Relative paths are resolved from the directory the import runs in, as Synapse
resolves them from its own working directory.

## Translating the config

`--translate-synapse-config <file>` writes a Tuwunel config from Synapse's and
exits. Use `-` for standard output. It needs no database. The file is written
with mode 0600, as it can hold secrets.

It translates:

| Synapse | Tuwunel |
|---|---|
| `server_name`, `signing_key_path`, `password_config.pepper` | The same values (the pepper as `authentication.imported_bcrypt_pepper`) |
| HTTP listeners serving `client` or `federation` | `port` and `address` |
| `x_forwarded` on every such listener | `ip_source = "rightmost_x_forwarded_for"`. If only some listeners had it, `ip_source` stays unset with a comment: Tuwunel has one `ip_source` for every port, so it would trust the header from clients that reach a port directly |
| `public_baseurl`, `serve_server_wellknown` | `well_known.client`, `well_known.server` |
| `federation_domain_whitelist` | `allowed_remote_server_names_experimental` |
| `trusted_key_servers` | `trusted_servers` |
| `ip_range_blacklist`, `url_preview_ip_range_blacklist` | `ip_range_denylist`, merged |
| `max_upload_size` | `max_request_size`. Where unset, Synapse's default of 50M (Tuwunel's own default is 24 MiB) |
| TURN settings | `turn_*` |
| `url_preview_enabled` | `url_preview_domain_explicit_allowlist = ["*"]`: Synapse previewed any domain, Tuwunel needs an allowlist |
| `email` | `[global.smtp]` |
| Registration, guest access, `auto_join_rooms`, presence, public room directory | The matching settings |
| `matrix-synapse-ldap3` module | `[global.ldap]` |
| `oidc_providers` | `[[global.identity_provider]]`, see below |
| `rc_login` | `rate_limiting.login`. A comment notes that Tuwunel counts failed attempts per account and client address, Synapse per account only |
| `rc_media_create` | `media.rc_create_per_second` and `rc_create_burst_count`. These are whole numbers, so a fractional rate rounds up, with a comment. A 0 refuses every `/create` in Synapse but turns the limit off in Tuwunel, so it becomes `max_pending_uploads = 0` |
| One `synapse-s3-storage-provider` | The `synapse_media` storage provider. Its `sse_customer_key` becomes `kms`, base64-encoded |

For OIDC providers:

- A provider with `attribute_requirements` gets `registration = false` and a
  refusal comment, as Tuwunel checks no claims. Accounts the import linked
  still log in, so restrict the client at the IdP.
- A `user_mapping_provider` whose templates each read one claim (such as
  `{{ user.preferred_username }}`, optionally with `| lower` for the localpart)
  becomes `subject_claim` and `userid_claims`. Any other template, or a custom
  mapping module, is refused in a comment.
- A second provider with the same `issuer` is refused in a comment and left
  out. Tuwunel identifies a user by issuer and subject alone, so the two would
  share one set of identities. Synapse kept them apart by `idp_id`.

Each setting that maps only in part, or not at all, gets a comment. Other
`rc_*` limits get a comment saying what Tuwunel has instead (usually no such
limit). The refusals and warnings that come from the config itself head the
file; the checks that need the database run only at import.

Appservice registrations are imported into the database, so the file doesn't
list them. Listing them again under `[global.appservice]` or `appservice_dir`
stops Tuwunel from starting.

## Settings to set by hand

| Setting | Value |
|---|---|
| `server_name` | Synapse's `server_name`, unchanged |
| `federation.signing_key_path` | Synapse's `signing_key_path`, so other servers keep trusting this one. Make the file readable only by Tuwunel's user |
| `authentication.imported_bcrypt_pepper` | Synapse's `password_config.pepper`, if it had one. With MAS: the secret of MAS's `bcrypt` password scheme, if any |
| `authentication.imported_argon2_secret` | With MAS only: the secret of MAS's `argon2id` password scheme, if it had one |
| `[[global.identity_provider]]` | One per single sign-on provider that users logged in with (Synapse's `oidc_providers`, or MAS's `upstream_oauth2.providers`), with the same `issuer_url`. If Synapse's `user_mapping_provider` set `subject_claim` (GitHub's preset uses `id`), set the same `subject_claim` here, or those links are reported and not kept. A `subject_template` that reads one claim (`{{ user.uid }}`) maps the same way; a longer template or a custom mapping module can't be matched. The redirect (callback) URI changes from Synapse's `<public_baseurl>/_synapse/client/oidc/callback` to Tuwunel's `callback_url`, `https://<your matrix host>/_tuwunel/sso/callback/<client_id>`. Add it to the client's allowed redirect URIs at the IdP before the cutover, or sign-in fails at the IdP. With MAS, the IdP has MAS's callback (`/upstream/callback/<provider id>`), so it needs the new URI too |
| `[global.ldap]` | If Synapse authenticated with `matrix-synapse-ldap3`. Its users have no password in Synapse; they log in through Tuwunel's LDAP, which finds their accounts by localpart |
| `[global.smtp]` | If users bound email addresses or had email notifications. Password reset by email needs it. Without it, email pushers are left out and named in the report |
| `well_known.client` and `authentication.oidc.native_auth = true` | With MAS: Tuwunel's own OAuth server takes over MAS's sessions and clients. See [OIDC Authorization](../authentication/oidc-server.md) |
| `well_known.server` | If Synapse served `/.well-known/matrix/server` itself (`serve_server_wellknown`). The translation writes Synapse's answer: the server name on port 443, unless it names a port. Without it, other servers lose the delegation when their cached copy expires, a day or two after the cutover |

Imported password hashes are re-hashed with Tuwunel's own scheme at each
user's next login. After that, the pepper and secret are no longer used.

## Settings that keep Synapse's behaviour

| Setting | Synapse's behaviour |
|---|---|
| `rooms.relations.bundle_edits = true` | Events carry their latest edit in `unsigned.m.relations` (MSC3925), so clients show edited messages without fetching the edit |
| `rooms.relations.bundle_references = true` | Events carry their references (`m.reference`) in `unsigned.m.relations` (MSC2675) |
| `profile.allow_device_name_federation = true` | Only if Synapse had `allow_device_name_lookup_over_federation: true`: other servers see device names |
| `http.ip_source` | Behind a reverse proxy: the header the proxy appends (for nginx, `rightmost_x_forwarded_for`), as Synapse needed `x_forwarded`. Appservice `ip_range_whitelist` checks use it |

## Settings that don't carry over

Tuwunel handles these differently or not at all. None of them stops the
import.

| Synapse setting | What to do |
|---|---|
| `modules`, `password_providers`, `spam_checker` | Tuwunel runs no Synapse modules. For `matrix-synapse-ldap3`, set `[global.ldap]`. For others, find a Tuwunel feature or drop them |
| SAML and CAS logins | Tuwunel has neither. Move those users to OIDC or LDAP with the same localparts, or have them set a password before the cutover |
| `jwt_config` | Configure Tuwunel's `[global.jwt]` to match |
| `federation_domain_whitelist` | Tuwunel federates with every server unless told otherwise: use the translated allowlist |
| `trusted_key_servers` other than matrix.org | Use the translated `trusted_servers` |
| Serving as a key notary | Synapse answered `/_matrix/key/v2/query` for other servers' keys; Tuwunel serves only its own (`/_matrix/key/v2/server`). Servers that list this one in their `trusted_key_servers` need another notary before the cutover, or they can't fetch the keys of servers that are offline |
| `old_signing_keys` entry whose `expired_ts` is before events it signed | Other servers refuse those events in room versions 5 and up, from Synapse as from Tuwunel, which serves Synapse's `expired_ts`. The warning names the latest such event's time: set `expired_ts` to at least that, then import |
| TLS listeners | Set Tuwunel's `[global.tls]`, or terminate TLS in a reverse proxy |
| `retention`, `media_retention` | Tuwunel purges no history or media on a schedule. Room retention policies (`m.room.retention`) and account expiry (`account_validity`) are not applied. Tuwunel's `rooms.redaction.retention_seconds` is unrelated: it expires the originals of redacted events |
| `email.enable_notifs` | Email pushers are imported only with `[global.smtp]` set and the address still on the account; the report names any left out. Imported notifications are never mailed |
| `enable_media_repo: false` | A media worker served media. Pass that worker's config file too, so `media_store_path` is taken from it |
| Rate limits other than `rc_login` and `rc_media_create`, per-user rate limit overrides | Set Tuwunel's own |

## Appservices

Registrations are stored as written. Tuwunel honours their
`ip_range_whitelist`: from any other address the `as_token` is unknown, as in
Synapse. The address is the connection's own unless `ip_source` names a
header. Otherwise a forwarding header from a client is ignored, even from a
loopback address. Name a header only behind a proxy that sets it, and prefer
the rightmost forms, which a client can't forge. (Synapse read the leftmost
`X-Forwarded-For`.)

Older bridges' unstable `de.sorunome.msc2409.push_ephemeral` key counts as
`receive_ephemeral`, so they keep getting typing, receipts and presence.

## PostgreSQL TLS

TLS follows libpq's `sslmode`:

- `prefer` (the default) and `require` encrypt without checking the server's
  certificate.
- `verify-ca` and `verify-full` check it against `sslrootcert` (a PEM file),
  or against the system's roots when `sslrootcert` is unset or `system`.

Managed databases that require TLS, such as RDS, work with
`?sslmode=verify-full&sslrootcert=<their CA bundle>`.

A client certificate is `sslcert` and `sslkey`: PEM files, given together. The
key must have mode 0600, or 0640 if root owns it, as libpq requires.
`sslpassword`, `sslcrl` and `sslcrldir` aren't supported, so the key must be
unencrypted.

`channel_binding=require` binds SCRAM to the TLS session
(`tls-server-end-point`) and refuses a connection without TLS.

Over a Unix socket (`host=/run/postgresql`, or `%2Frun%2Fpostgresql` as a
URL's host), `sslmode` is ignored, as in libpq.

A failed connection or query shows PostgreSQL's severity, SQLSTATE code and
message, plus its detail and hint when sent. For example, a wrong password
stops with `Cannot connect to the database: FATAL 28P01: password
authentication failed for user "synapse"`. A missing database gives
`FATAL 3D000`, and a role over its connection limit `FATAL 53300`. The message
never includes the connection string or its password.

## Refusals

The import checks everything before it writes anything, lists every problem
it finds, and stops. Checks on the run mode itself (finished, stopped,
shadow and delta imports) stop it straight away.

| Refusal | What to do |
|---|---|
| `server_name` differs | Set Tuwunel's `server_name` to Synapse's, in a new database |
| Signing key differs, or Synapse's can't be read | Set `federation.signing_key_path` to Synapse's key file, in a new database |
| Schema not supported | Upgrade Synapse to a supported release (the message names the range) and let its background updates finish |
| `--synapse-db` is not a Synapse database | Point it at Synapse's main database |
| `authentication.imported_bcrypt_pepper` must be set | Copy `password_config.pepper` (or leave both unset) |
| Synapse delegates logins to MAS | Pass `--mas-db` and `--mas-config` |
| `--mas-db` given, but Synapse doesn't delegate | Drop `--mas-db` |
| MAS serves a different server name | Pass the MAS that belongs to this Synapse |
| MAS release isn't supported (a column is missing) | Upgrade MAS |
| MAS password scheme has a secret | Set `authentication.imported_bcrypt_pepper` or `imported_argon2_secret` to it |
| MAS's config has no password scheme version N | Pass the MAS config that hashed those passwords |
| Tuwunel's OAuth server is off, but MAS has live sessions | Set `well_known.client` and an identity provider or `authentication.oidc.native_auth` |
| Database still in use | Stop Synapse, every worker and MAS, and any admin tool holding a connection |
| SQLite `-wal`/`-journal` holds changes, or `-shm` shows it open | Stop Synapse cleanly. After a crash, open the file once with `sqlite3`, which writes the changes in |
| `federation_inbound_events_staging` isn't empty | Start Synapse, let it process them, stop it |
| `background_updates` isn't empty | Start Synapse, let them finish, stop it |
| `partial_state_rooms` isn't empty | Start Synapse and wait. If a room's other servers are gone, leave it, or delete it (`DELETE /_synapse/admin/v2/rooms/<room>` with `"purge": true`) |
| Synapse has a user named like Tuwunel's server user | Set `server_user_localpart` to an unused name, in a new database |
| The Tuwunel database already has users | Use a new database, or `--import-resume` for an import that stopped |
| The database already holds a finished import | Use a new database |
| An import into this database stopped partway | Run again with `--import-resume` |
| `media_storage_providers` is set and local media files are missing | Configure the `synapse_media` storage provider, or copy them back: see [Media in S3](synapse-import-planning.md#media-in-s3) |
| The `synapse_media` storage provider holds none of the missing files | Check its bucket, `base_path`, endpoint and `use_vhost_request` against Synapse's S3 provider |
| `databases:` keeps `state` in its own database | Pass it as `--synapse-state-db` (or `TUWUNEL_SYNAPSE_STATE_DB`) |
| `--synapse-state-db` given, but the config keeps state in the main database, or it has no `state_groups` table | Drop it, or point it at the right database |
| Two media workers with different stores, or a main process serving media from another store | Copy one store into the other |
| The database holds a shadow import | Run `--import-delta`, not a plain import |
| `--import-delta` without a shadow | Run `--import-shadow` first, or a plain import |
| `--import-shadow` on a live SQLite file | Shadow-import a `sqlite3 ... ".backup"` copy |
| The delta can't bring the shadow up to date (room deleted or purged, user erased, history backfilled into the middle of a room outside a gap the shadow reserved, or more than 32,768 events into one) | Import into a new database: a new shadow, or a plain import |

In a dry run or a shadow import, these refusals are warnings instead:
database in use, queued federation events and unfinished background updates.

## Warnings

Warnings go to the log and the report's `warnings`. None stops the import,
but act on each before the cutover. A warning is one of:

- a [setting that doesn't carry over](#settings-that-dont-carry-over);
- a worker config, or a non-`.yaml` file in a config directory, that was left
  out, or a media worker's `media_store_path` that was used;
- a signing key readable by group or others, or a config file readable by
  every local user;
- `media_storage_providers` set, with how many local files the import found
  and where;
- in a dry run or shadow import, a live-server condition listed under
  [Refusals](#refusals).
