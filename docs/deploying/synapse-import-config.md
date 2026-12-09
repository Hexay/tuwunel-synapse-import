# Synapse import: configuration

Part of [Migrating from Synapse](migrating-from-synapse.md).

## Synapse config files

Pass `--import-synapse` once per `-c` Synapse runs with, in the same order: a
file, or a directory whose `*.yaml` files are read in name order. They merge
as in Synapse, a later file's top-level keys replacing earlier ones whole. The
Debian package needs `--import-synapse /etc/matrix-synapse/homeserver.yaml
--import-synapse /etc/matrix-synapse/conf.d`. Worker configs (any file with
`worker_app` or `worker_name`) are left out with a warning, except a media
worker's (`synapse.app.media_repository`, `enable_media_repo: true`, or the
one `media_instance_running_background_jobs` names): its `media_store_path`
is taken. Two media workers with different stores, or a main process that
still serves media from another, are refused. Any other setting only a
worker had must be in the main config.

One more file passed last overrides a setting for the import only. Use it
when the import runs somewhere paths differ from Synapse's (a container's
`/data`, a copied media store):

```yaml
media_store_path: /srv/synapse-media
signing_key_path: /srv/synapse/example.org.signing.key
app_service_config_files: [/srv/synapse/bridges/whatsapp.yaml]
```

Relative paths are read from the directory the import runs in, as Synapse
reads them from its own working directory.

## Translating the config

`--translate-synapse-config <file>` (`-` for standard output) needs no
database. It writes `server_name`, `signing_key_path`, the pepper, ports,
`well_known`, federation policy (`federation_domain_whitelist` as
`allowed_remote_server_names_experimental`, `trusted_key_servers` as
`trusted_servers`, IP denylists), the upload limit (Synapse's default 50M
where unset; Tuwunel's own is 24 MiB), TURN, URL previews (Synapse previewed
any domain, Tuwunel needs an allowlist, so it writes `*`), `email` as `smtp`,
registration and guest access, presence, OIDC providers and LDAP, `rc_login`
as `rate_limiting.login` (a comment notes that Tuwunel counts failed attempts
per account and client address, Synapse per account), `rc_media_create` as
`media.rc_create_per_second` and `rc_create_burst_count` (whole numbers: a
fractional rate rounds up, with a comment; a 0, which in Synapse refuses every
`/create` and in Tuwunel turns the limit off, becomes `max_pending_uploads =
0`), one `synapse-s3-storage-provider` as the
`synapse_media` storage provider (its `sse_customer_key` as `kms`,
base64-encoded), and `x_forwarded` on every listener as
`ip_source = "rightmost_x_forwarded_for"` (with `x_forwarded` on only some,
`ip_source` stays unset and a comment says why: Tuwunel has one `ip_source`
for every port, so it would trust the header from clients that reach a port
directly). An OIDC provider with `attribute_requirements` gets
`registration = false` and a refusal comment, as Tuwunel checks no claims:
accounts the import linked still log in, so restrict the client at the IdP.
A `user_mapping_provider` whose
templates each read one claim (`{{ user.preferred_username }}`, optionally
`| lower` for the localpart) becomes `subject_claim` and `userid_claims`; any
other template, or a custom mapping module, is refused in a comment. A second
provider with the same `issuer` is refused in a comment and left out: Tuwunel
keys an identity by issuer and subject alone, so the two would share one set
of identities, where Synapse kept them apart by `idp_id`. Each
setting that maps only in part, or not at all, gets a comment, and every
refusal and warning below heads the file. The file is written mode 0600, as
it can hold secrets.

Every other `rc_*` limit gets its own comment saying what Tuwunel has instead
(mostly no such limit). Appservice registrations
are imported into the database, so the file doesn't list them; listing them
again under `[global.appservice]` or `appservice_dir` stops Tuwunel starting.

## Settings to set by hand

| Setting | Value |
|---|---|
| `server_name` | Synapse's `server_name`, unchanged |
| `federation.signing_key_path` | Synapse's `signing_key_path`, so other servers keep trusting this one. Make it readable only by Tuwunel's user |
| `authentication.imported_bcrypt_pepper` | Synapse's `password_config.pepper`, if it had one. With MAS: the secret of MAS's `bcrypt` password scheme, if any |
| `authentication.imported_argon2_secret` | With MAS only: the secret of MAS's `argon2id` password scheme, if it had one |
| `[[global.identity_provider]]` | One per single sign-on provider users logged in with (Synapse's `oidc_providers`, or MAS's `upstream_oauth2.providers`), with the same `issuer_url`. Where Synapse's `user_mapping_provider` set `subject_claim` (GitHub's preset uses `id`), set the same `subject_claim` here, or those links are reported and not kept. A `subject_template` reading one claim (`{{ user.uid }}`) maps the same way; a longer template or a custom mapping module can't be matched. The redirect (callback) URI changes: Synapse's was `<public_baseurl>/_synapse/client/oidc/callback`, Tuwunel's is `callback_url`, `https://<your matrix host>/_tuwunel/sso/callback/<client_id>`. Add it to the client's allowed redirect URIs at the IdP before the cutover, or sign-in fails at the IdP. MAS users: the IdP had MAS's callback (`/upstream/callback/<provider id>`), so it needs the new URI too |
| `[global.ldap]` | If Synapse authenticated with `matrix-synapse-ldap3`: its users have no password in Synapse, and log in again through Tuwunel's LDAP, which finds their accounts by localpart |
| `[global.smtp]` | If users bound email addresses or had email notifications: password reset by email needs it, and without it email pushers are left out and named in the report |
| `well_known.client` and `oidc_native_auth = true` | With MAS: Tuwunel's own OAuth server takes over MAS's sessions and clients. See [OIDC Authorization](../authentication/oidc-server.md) |
| `well_known.server` | If Synapse served `/.well-known/matrix/server` itself (`serve_server_wellknown`; the translation writes Synapse's answer, the server name on port 443 unless it names a port). Without it other servers lose the delegation when their cached copy expires, a day or two after the cutover |

Imported password hashes are re-hashed with Tuwunel's own scheme at each
user's next login, after which the pepper and secret are no longer used.

## Settings that keep Synapse's behaviour

| Setting | Synapse's behaviour |
|---|---|
| `bundle_edit_relations = true` | Events carry their latest edit in `unsigned.m.relations` (MSC3925), so clients show edited messages without fetching the edit |
| `bundle_reference_relations = true` | Events carry their references (`m.reference`) in `unsigned.m.relations` (MSC2675) |
| `allow_device_name_federation = true` | Only if Synapse had `allow_device_name_lookup_over_federation: true`: other servers see device names |
| `ip_source` | Behind a reverse proxy: the header the proxy appends (for nginx, `rightmost_x_forwarded_for`), as Synapse needed `x_forwarded`. Appservice `ip_range_whitelist` checks use it |

## Settings that don't carry over

Tuwunel has no equivalent for these; the import warns and goes on:

| Synapse setting | What to do |
|---|---|
| `modules`, `password_providers`, `spam_checker` | Tuwunel runs no Synapse modules. For `matrix-synapse-ldap3`, set `[global.ldap]`. Others: find a Tuwunel feature or drop them |
| SAML, CAS and JWT logins | Move those users to OIDC, or have them set a password before the cutover |
| `federation_domain_whitelist` | Tuwunel federates with every server unless told: use the translated allowlist |
| `trusted_key_servers` other than matrix.org | Use the translated `trusted_servers` |
| Serving as a key notary | Synapse answered `/_matrix/key/v2/query` for other servers' keys; Tuwunel serves only its own (`/_matrix/key/v2/server`). Servers that list this one in their `trusted_key_servers` need another notary before the cutover, or they can't fetch keys of servers that are offline |
| `old_signing_keys` entry whose `expired_ts` is before events it signed | Other servers refuse those events in room versions 5 and up, from Synapse as from Tuwunel, which serves Synapse's `expired_ts`. The warning names the latest such event's time: set `expired_ts` to at least that, then import |
| TLS listeners | Terminate TLS in a reverse proxy |
| `retention`, `media_retention` | Tuwunel purges no history or media on a schedule: room retention policies (`m.room.retention`) and account expiry (`account_validity`) are not applied. Its own `rooms.redaction.retention_seconds` is unrelated: it expires the originals of redacted events |
| `email.enable_notifs` | Notification email is sent only with `[global.smtp]`; imported notifications are never mailed |
| `enable_media_repo: false` | Synapse's media was served elsewhere; Tuwunel serves its own |
| Rate limits other than `rc_login` and `rc_media_create`, per-user rate limit overrides | Set Tuwunel's own |

## Appservices

Registrations are stored as written. Tuwunel honours their
`ip_range_whitelist`: from any other address the `as_token` is unknown, as in
Synapse. The address is the connection's own unless `ip_source` names a
header: a forwarding header a client sends is otherwise ignored, even from a
loopback address. Name one only behind a proxy that sets it, and prefer the
rightmost forms, which a client can't forge (Synapse read the leftmost
`X-Forwarded-For`). The unstable `de.sorunome.msc2409.push_ephemeral` key of older
bridges counts as `receive_ephemeral`, so they keep getting typing, receipts
and presence.

## PostgreSQL TLS

TLS follows libpq's `sslmode`: the default `prefer` and `require` encrypt
without checking the server's certificate; `verify-ca` and `verify-full`
check it against `sslrootcert` (a PEM file), or the system's roots when it is
unset or `system`. Managed databases that require TLS (RDS and the like) work
with `?sslmode=verify-full&sslrootcert=<their CA bundle>`. A client
certificate is `sslcert` and `sslkey` (PEM files, given together; the key
mode 0600, or 0640 if root owns it, as libpq requires); `sslpassword` isn't
supported, so the key must be unencrypted. `channel_binding=require` binds
SCRAM to the TLS session (`tls-server-end-point`), and refuses a connection
without TLS. Over a Unix
socket (`host=/run/postgresql`, or `%2Frun%2Fpostgresql` as a URL's host),
`sslmode` is ignored, as in libpq.

A failed connection or query names PostgreSQL's severity, SQLSTATE code and
message, and its detail and hint when it sends them: a wrong password stops
with `Cannot connect to the database: FATAL 28P01: password authentication
failed for user "synapse"`, a missing database with `FATAL 3D000`, a role
over its connection limit with `FATAL 53300`. The message doesn't include
the connection string or its password.

## Refusals

The import refuses to start, listing every problem at once. Nothing is
written.

| Refusal | What to do |
|---|---|
| `server_name` differs | Set Tuwunel's `server_name` to Synapse's, in a new database |
| Signing key differs, or Synapse's can't be read | Set `federation.signing_key_path` to Synapse's key file, in a new database |
| Schema not supported | Upgrade Synapse to a release in range, let its background updates finish |
| `authentication.imported_bcrypt_pepper` must be set | Copy `password_config.pepper` (or leave both unset) |
| Synapse delegates logins to MAS | Pass `--mas-db` and `--mas-config` |
| `--mas-db` given, but Synapse doesn't delegate | Drop `--mas-db` |
| Database still in use | Stop Synapse, every worker and MAS (or an admin tool holding a connection) |
| SQLite `-wal`/`-journal` holds changes, or `-shm` shows it open | Stop Synapse cleanly; after a crash, open the file once with `sqlite3`, which writes the changes in |
| `federation_inbound_events_staging` isn't empty | Start Synapse, let it process them, stop it |
| `background_updates` isn't empty | Start Synapse, let them finish, stop it |
| `partial_state_rooms` isn't empty | Start Synapse and wait. If a room's other servers are gone, leave it, or delete it (`DELETE /_synapse/admin/v2/rooms/<room>` with `"purge": true`) |
| Synapse has a user named like Tuwunel's server user | Set `server_user_localpart` to an unused name, in a new database |
| The Tuwunel database already has users | Use a new database, or `--import-resume` for an import that stopped |
| `media_storage_providers` is set and local media files are missing | Configure the `synapse_media` storage provider, or copy them back: see [Media in S3](synapse-import-planning.md#media-in-s3) |
| `databases:` keeps `state` in its own database | Pass it as `--synapse-state-db` (or `TUWUNEL_SYNAPSE_STATE_DB`) |
| The database holds a shadow import | Run `--import-delta`, not a plain import |
| `--import-delta` without a shadow | Run `--import-shadow` first, or a plain import |
| `--import-shadow` on a live SQLite file | Shadow-import a `sqlite3 ... ".backup"` copy |
| The delta can't bring the shadow up to date (room deleted or purged, user erased, history backfilled into the middle of a room outside a gap the shadow reserved, or more than 32,768 events into one) | Import into a new database: a new shadow, or a plain import |

In a dry run or a shadow import, the live-server refusals (database in use,
queued federation events, background updates, partial-state rooms) are
warnings instead.

## Warnings

Warnings go to the log and the report's `warnings`. Each is one of the
[settings that don't carry over](#settings-that-dont-carry-over), a worker
config left out, or a live-server condition in a dry run or shadow. Act on
each before the cutover; none stops the import.
