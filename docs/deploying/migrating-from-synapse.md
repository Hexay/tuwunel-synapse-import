# Migrating from Synapse

`tuwunel --import-synapse` moves a stopped Synapse server into a new Tuwunel
database, keeping its server name and signing key. Users keep their accounts,
passwords, rooms and history, with their read receipts, unread and highlight
counts and notification lists. Logged-in clients stay logged in and keep their
encryption keys and backups. Other servers see the same server as before.

It reads Synapse's database (PostgreSQL or SQLite) and `homeserver.yaml`, and, for a
Synapse that delegated logins to the Matrix Authentication Service (MAS),
MAS's database and config too. Synapse's databases are only read.

## Requirements

- Synapse 1.100 to 1.164 (database schema 84 to 95). Upgrade an older Synapse
  first, and let it finish its background updates.
- Synapse's database, on PostgreSQL or SQLite. A SQLite database is read
  where it lies; MAS's database is always PostgreSQL. PostgreSQL TLS follows
  libpq's `sslmode`: the default `prefer` and
  `require` encrypt without checking the server's certificate; `verify-ca`
  and `verify-full` check it against `sslrootcert` (a PEM file), or the
  system's roots when it is unset or `system`. Client certificates aren't
  supported. Managed databases that require TLS (RDS and the like) work with
  `?sslmode=verify-full&sslrootcert=<their CA bundle>`.
- A Tuwunel built with the `synapse_import` feature:
  `cargo build --release --features synapse_import`.
- A new, empty Tuwunel database.

## 1. Configure Tuwunel

Pass `--import-synapse` once per `-c` Synapse runs with, in the same order: a
file, or a directory whose `*.yaml` files are read in name order. They merge
as in Synapse, a later file's top-level keys replacing earlier ones whole. The
Debian package needs `--import-synapse /etc/matrix-synapse/homeserver.yaml
--import-synapse /etc/matrix-synapse/conf.d`. Worker configs (any file with
`worker_app` or `worker_name`) are left out with a warning; a setting only a
worker had, such as a media worker's `media_store_path`, must be in the main
config. One more file passed last overrides a setting for the import only.

Start from a translation of Synapse's config:

```text
tuwunel --import-synapse homeserver.yaml --translate-synapse-config tuwunel.toml
```

It needs no database. It writes `server_name`, `signing_key_path`, the
pepper, ports, `well_known`, federation policy (`federation_domain_whitelist`
as `allowed_remote_server_names_experimental`, `trusted_key_servers` as
`trusted_servers`, IP denylists), the upload limit (Synapse's default 50M where
unset; Tuwunel's own is 24 MiB), TURN, URL previews (Synapse previewed any
domain, Tuwunel needs an allowlist, so it writes `*`), `email` as `smtp`,
registration and guest access, presence, OIDC providers and LDAP. Each setting
that maps only in part, or not at all, gets a comment, and everything the
preflight would refuse or warn about heads the file. Read it all before using
it: `database_path` is a placeholder.

Otherwise configure Tuwunel as you would for a new server, plus these
settings:

| Setting | Value |
|---|---|
| `server_name` | Synapse's `server_name`, unchanged |
| `federation.signing_key_path` | Synapse's `signing_key_path`, so other servers keep trusting this one |
| `authentication.imported_bcrypt_pepper` | Synapse's `password_config.pepper`, if it had one. With MAS: the secret of MAS's `bcrypt` password scheme, if any |
| `authentication.imported_argon2_secret` | With MAS only: the secret of MAS's `argon2id` password scheme, if it had one |
| `[[global.identity_provider]]` | One per single sign-on provider users logged in with (Synapse's `oidc_providers`, or MAS's `upstream_oauth2.providers`), with the same `issuer_url`. Where Synapse's `user_mapping_provider` set `subject_claim` (GitHub's preset uses `id`), set the same `subject_claim` here, or those links are reported and not kept. A `subject_template` or a custom mapping module can't be matched |
| `[global.ldap]` | If Synapse authenticated with `matrix-synapse-ldap3`: its users have no password in Synapse, and log in again through Tuwunel's LDAP, which finds their accounts by localpart. The report names every Synapse module, none of which Tuwunel runs |
| `[global.smtp]` | If users bound email addresses or had email notifications: password reset by email needs it, and without it their email pushers are left out and named in the report |
| `well_known.client` and `oidc_native_auth = true` | With MAS: Tuwunel's own OAuth server takes over MAS's sessions and clients. See [OIDC Authorization](../authentication/oidc-server.md) |

Imported password hashes are re-hashed with Tuwunel's own scheme at each
user's next login, after which the pepper and secret are no longer used.

Some of Tuwunel's defaults differ from what Synapse's clients are used to.
These settings keep Synapse's behaviour:

| Setting | Synapse's behaviour |
|---|---|
| `bundle_edit_relations = true` | Events carry their latest edit in `unsigned.m.relations` (MSC3925), so clients show edited messages without fetching the edit |
| `bundle_reference_relations = true` | Events carry their references (`m.reference`) in `unsigned.m.relations` (MSC2675) |
| `allow_device_name_federation = true` | Only if Synapse had `allow_device_name_lookup_over_federation: true`: other servers see device names. See [Differences clients may notice](#differences-clients-may-notice) |

Copy or mount Synapse's media store and any appservice registration files
where `homeserver.yaml` says they are, or edit a copy of `homeserver.yaml` to
point at them. Relative paths in it are read from the directory the import
runs in, as Synapse reads them from its own working directory.

Appservice registrations are stored as written. Tuwunel honours their
`ip_range_whitelist`: from any other address the `as_token` is unknown, as in
Synapse. The address is the connection's own unless `ip_source` names a
header, and a header is read only as `ip_source` says, whatever the peer, so a
client can't claim an allowed address in it. Behind a reverse proxy, set
`ip_source` to the header the proxy appends (for nginx,
`rightmost_x_forwarded_for`), as Synapse needs `x_forwarded`. The unstable `de.sorunome.msc2409.push_ephemeral` key of
older bridges counts as `receive_ephemeral`, so they keep getting typing,
receipts and presence.

## 2. Rehearse

Rehearse with Synapse still running, against a copy of its database
(`pg_dump`, or a snapshot), or against the live one:

```text
tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
  --synapse-db postgresql://synapse@localhost/synapse_copy \
  --import-dry-run --import-report report.json --import-verify
```

For SQLite, `--synapse-db` is the path to the database file, as it is or as
`sqlite:<path>`. Rows SQLite holds that don't fit their column's type (text
in a number column, or text that isn't UTF-8) are skipped and named in the
report; PostgreSQL would have refused them. Copy a running
Synapse's with `sqlite3 homeserver.db ".backup copy.db"`, which takes a
consistent copy, rather than copying the file, and rehearse against the copy.

The database URLs can instead be given in `TUWUNEL_SYNAPSE_DB` and
`TUWUNEL_MAS_DB`, keeping passwords off the command line.

`--import-dry-run` imports into a throwaway database beside the real one and
deletes it afterwards; media files are checked for, not copied. Read the
report: its `warnings` list what the config can't carry over, its `skipped`
list names everything that won't come across (see
[What stays behind](#what-stays-behind)), and the counts show what will. The
log groups `skipped` by kind, with a count and a few samples each; the report
keeps every line. `--import-verify` checks the throwaway database against
Synapse's before it is deleted (media aside).

The run's length, plus `media_copy_estimate_secs`, is a guide to the downtime
the real import needs. The dry run reads only the first 256 MiB of media and
times that, so the estimate is the media store's read speed applied to all of
`media_bytes`; writing the copy adds to it. `--import-verify` at the cutover
is a second full pass inside the downtime.

Against a live database the dry run reads one consistent read-only snapshot.
What only a running Synapse causes (other clients connected, queued
federation events, unfinished background updates, partial-state rooms) is a
warning there and a refusal in a real import. The snapshot holds back
PostgreSQL's vacuum for as long as the run lasts, so a very large live
database grows meanwhile; prefer a copy for those.

### Shortening the downtime

Media can be copied ahead, while Synapse still runs, into the database the
import will use:

```text
tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
  --synapse-db postgresql://synapse@localhost/synapse --import-media-only
```

Run it as often as you like; each run copies only files not yet there. At
cutover the import then copies only media uploaded since, and removes copies
of media Synapse has quarantined or deleted in the meantime. The pre-sync
reads Synapse's database while Synapse runs, which the import itself refuses.

The whole import can run ahead too. `--import-shadow` imports a running
Synapse into the new database from one consistent snapshot, and records how
far Synapse's event stream had got. Don't start Tuwunel on that database. At
cutover, stop Synapse and run the same command with `--import-delta` in place
of `--import-shadow`. The delta imports only the events Tuwunel doesn't hold
yet, plus rooms created since, and applies everything else Synapse changed in
the meantime: new and removed devices, logins and logouts, claimed keys,
delivered to-device messages, deactivations, admin rights, locks and
suspensions, passwords, profiles, push rules, key backups, SSO links,
appservice registrations, rejected invites, tags, aliases, directory listings,
media and account data. If it stops partway, run it again; a shadow that
stopped partway is finished either by `--import-shadow --import-resume` while
Synapse runs, or by the delta. A SQLite Synapse can't be shadow-imported while
it runs: shadow-import a `.backup` copy, then run the delta on the real file.
The delta refuses, before it
writes anything, when it can't carry a change over. That happens if a room
was deleted or purged, a user was erased, or Synapse backfilled older history
since the shadow. Import into a new database then. A shadow run also counts
as a media pre-sync.

Rooms are imported side by side, four at a time by default, each on two more
connections to Synapse's database. `--import-room-workers N` changes that;
more helps a server with many rooms when PostgreSQL and the disk have spare
capacity, and one room's import is never split.

For scale: a 2.6 GB Synapse database (303,000 events in 2,044 rooms, one with
20,000 members and 200,000 messages, 4.4 million state rows) imported in about
two and a half minutes on a busy 16-core test machine, peaking at 4 GB of memory;
verifying it took another minute. The largest room sets both the time and the
memory, so give the import a few GB more than that on a server with very
large rooms.

`--import-verify` reads everything again. On a large server, run the import
without it, copy Tuwunel's database before starting Tuwunel, and run
`--import-verify-only` on the copy while Tuwunel serves.

The import refuses to start, listing every problem at once, if something is
wrong: a different server name or signing key, an unsupported schema, a
missing pepper, Synapse still connected to its database, unfinished Synapse
work, or a Tuwunel database that already has users. Synapse's config can
refuse it too:

- `media_storage_providers` (S3 and the like): Synapse may have deleted the
  local copies, and the import reads only `media_store_path`. Copy the media
  back (`aws s3 sync s3://<bucket>/ <media_store_path>/`), then pass one more
  file, last, with `media_storage_providers: []`.
- `databases:` with the `state` data store in its own database: pass that one
  as `--synapse-state-db` (or `TUWUNEL_SYNAPSE_STATE_DB`).

It warns, and goes on, for settings Tuwunel handles differently or not at
all: `modules` and `password_providers` (Tuwunel runs no Synapse modules; for
`matrix-synapse-ldap3`, set `[global.ldap]` and LDAP users log in with the
same localpart), SAML, CAS and JWT logins, `serve_server_wellknown` (set
`well_known.server`, or other servers lose the delegation when their cached
copy expires, a day or two after the cutover), `federation_domain_whitelist`
(Tuwunel federates with every server unless told otherwise),
`trusted_key_servers` other than matrix.org, a TLS listener, `retention` and
`media_retention` (Tuwunel never purges), email notifications (sent only with
`[global.smtp]`),
and `enable_media_repo: false`.

Rooms Synapse joined with partial state (faster joins) block the import until
Synapse has fetched their full state; the refusal names them. If a room's
other servers are gone and it never finishes, leave the room, or delete it
with Synapse's admin API (`DELETE /_synapse/admin/v2/rooms/<room>` with
`"purge": true`), then stop Synapse again.

## 3. Cut over

1. Stop Synapse and all its workers (and MAS). The import refuses while
   anything else is connected to their databases. For SQLite, it refuses
   while a `-wal` or `-journal` file beside the database holds changes, or a
   `-shm` file shows it open: stop Synapse cleanly (or, after a crash, open
   the database once with `sqlite3`, which writes the changes into it).
2. Run the import against the real databases:

   ```text
   tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
     --synapse-db postgresql://synapse@localhost/synapse --import-report report.json \
     --import-verify --import-verify-report verify.json
   ```

   For SQLite, pass the file: `--synapse-db /var/lib/synapse/homeserver.db`.
   With MAS, add `--mas-db postgresql://mas@localhost/mas --mas-config mas-config.yaml`.
3. Check the verification passed (see [Verifying the import](#verifying-the-import)).
4. Start Tuwunel normally, and point the reverse proxy for the homeserver
   (and federation) at it in place of Synapse.

If the import stops partway (a crash, a full disk), fix the cause and run it
again with `--import-resume`: it reruns the first unfinished phase and
continues from there.

Other servers carry on as before. At its first start Tuwunel contacts every
server it shares a room with, which ends any backoff a server started while
Synapse was down, so each sends what it held back without waiting for its
next retry. Tuwunel keeps the signing keys Synapse had fetched from them, so
their past events still verify while one of them is offline, and every key
in Synapse's signing key file and `old_signing_keys`, so ours do too. Read
receipts and presence Synapse already sent aren't sent again.

Keep Synapse's database until you are satisfied. Going back means starting
Synapse on it again, after the steps in
[Rolling back to Synapse](rolling-back-to-synapse.md): anything sent to Tuwunel
in between is lost to it, and some sessions and encryption keys need care.

Clients open across the cutover carry on. Their next `/sync` sends Synapse's
`since` token, which Tuwunel can't read, so it answers with a full sync from
the start: every room restarts its timeline, and every peer's device list is
marked changed so encryption picks up devices added meanwhile. Sliding sync
connections start over the same way. Messages and room keys queued for a
device while it was away are delivered, including to sliding-sync clients that
kept Synapse's to-device position. History pagination tokens from Synapse keep
working: clients with a stored timeline (Element X's event cache, Element
Web's saved sync) still page with them, so the import records where Synapse
placed each event and `/messages` resolves Synapse's tokens against that, about
30 bytes per imported event.

## Verifying the import

`--import-verify` compares Synapse's database with what Tuwunel now holds,
after the import and before Tuwunel starts. To verify an import later
(before Tuwunel has run, since anything it does afterwards shows up as a
difference), use `--import-verify-only` in place of it: that opens Tuwunel's
database read-only and imports nothing. Both read Synapse's database in a
read-only transaction, so neither database is written.

It checks, Synapse against Tuwunel:

- users (and their deactivated, erased, admin, locked and suspended flags), profiles,
  devices, and that each device's access token still signs in as it;
- device keys, cross-signing keys, one-time key counts, unused fallback
  keys, key backup versions and their key counts;
- each room's version and directory listing; its whole timeline, in the
  order clients page it; its current state, entry by entry; its joined,
  invited and knocking members, including invites from other servers to rooms
  this server isn't in, and its users' knocks on them; and its forward
  extremities;
- in depth, for a sample of each room's events: the stored event against
  Synapse's (or its redaction, where Synapse has a redaction for it or the
  sender was erased), that its reference hash still gives its event ID, that
  its hashes and signatures re-verify against the keys either server holds
  (nothing is fetched), and that its whole auth chain is stored;
- aliases, account data, room tags, push rules, filters, read receipts, and
  local media (for a sample, byte for byte).

`--import-verify-sample N` sets the events per room checked in depth, and the
media files compared byte for byte (default 32; 0 checks every one), and
`--import-verify-seed` picks the sample, so a rerun checks the same events.
Everything else is checked in full, streaming, so memory doesn't grow with
history.

The summary goes to the log; `--import-verify-report verify.json` also
writes it as JSON, with a `verify.txt` summary beside it. Each domain shows
its counts on both sides, what matched, and what was excused: rows the
import reports as not imported (a malformed row, an event Tuwunel can't
store, a quarantined file) are excused rather than counted missing. Every
mismatch is listed with what it concerns, and any mismatch makes the run
exit with an error.

Events signed by a server whose key neither database holds are counted as
unverifiable.

## With MAS: keep its hostname

Clients that logged in through MAS learned MAS's address. Element X and
Element Web 1.12.24 or newer find Tuwunel through the homeserver and need
nothing more. Older Element Web sessions, and any tab left open across the
cutover, keep using MAS's hostname, so keep it served by Tuwunel, for
example with nginx:

```nginx
server {
    server_name auth.example.com;   # MAS's public hostname
    location = /.well-known/openid-configuration {
        proxy_pass http://tuwunel/.well-known/openid-configuration;
    }
    location = /oauth2/token  { proxy_pass http://tuwunel/_tuwunel/oidc/token; }
    location = /oauth2/revoke { proxy_pass http://tuwunel/_tuwunel/oidc/revoke; }
    location / { return 404; }
}
```

Older Element Web never forgets the address it logged in with, so keep this
until those clients have upgraded or logged in again.

## What stays behind

Pending invites from other servers, and your users' knocks on their rooms,
come across with the room preview Synapse showed. Rooms users forgot stay
forgotten, status messages are kept (everyone shows
offline until their client syncs again), and Synapse's cache of other servers'
media is carried over, so media from servers that are gone still loads.
Delayed events Synapse hadn't sent yet (MatrixRTC leave events, mostly) keep
their IDs and due times: one already overdue is sent when Tuwunel starts.
Devices keep the time and address Synapse last saw them at.

The report lists each of these it finds:

- Events Tuwunel can't store: old-room events with floats in their content,
  and rooms on a version Tuwunel doesn't support. Events Synapse rejected are
  counted (`rejected`), not imported: Tuwunel would treat them as accepted.
- Gaps in the middle of a room's history, which Synapse fills when a client
  pages back across one: Tuwunel only fetches history from before a room's
  oldest event, so those events stay missing.
- Open third-party (email) invites: Tuwunel can't redeem them when the
  address is bound to an account, so invite those users again.
- Phone numbers (Tuwunel binds email only), per-user rate limit overrides,
  and event, room and user reports.
- Email pushers Tuwunel can't mail, for want of SMTP or because the address
  isn't on the account. Imported notifications are never mailed: a pusher
  mails only what arrives after its first start.
- Restrictions Tuwunel has no exact equivalent for, mapped to the closest one:
  a shadow-banned user is suspended (they can read, but their sends fail
  visibly), and a user awaiting registration approval is locked until an
  admin unlocks them.
- Guests, the server-notices user (Tuwunel sends no server notices) and local
  room members without an account: each becomes a deactivated account, counted
  as `reserved`, so nobody can register the name and inherit its messages.
- To-device messages Synapse hadn't yet delivered to other servers, and
  deactivations it hadn't finished, whose users may still be in rooms.
- Synapse's cache of remote users' devices (`device_lists_remote_cache`),
  counted. Tuwunel keeps no copy of other servers' device keys and asks
  their server on every key query, so while a server is unreachable its
  users' devices and cross-signing keys can't be found: sessions that already
  know them keep encrypting to them, but a device signed in after the move
  sees none, and can't verify them, until that server is back. (Synapse's
  new sessions can't encrypt to them either: that needs one of their
  one-time keys, which only their server hands out.) Synapse's copy of
  remote users' cross-signing keys is imported, so your users' verification
  of remote users carries over.
- Work Synapse hadn't finished sending: appservice transactions (those bridges
  miss the events in them), device list updates and the latest events for
  other servers (they catch up from the next event they receive).
- Admin tasks Synapse hadn't finished, such as room deletions and history
  purges: run them again in Tuwunel's admin room.
- Thread subscriptions (MSC4306), sticky events (MSC4354; imported, and still
  sticky only until their hour is up), per-user experimental features, and
  rooms published in appservice network directories (bridges publish them
  again, or publish them in the public directory).
- Identity server bindings: Tuwunel doesn't talk to identity servers, so
  removing an address or deactivating an account leaves the binding there;
  remove it at the identity server if needed.
- Account expiry dates (`account_validity`) and room retention policies:
  Tuwunel neither expires accounts nor purges old messages.
- Cached remote media whose file was already gone from Synapse's media store,
  counted: Tuwunel fetches it again on demand. Remote thumbnails are
  generated again.
- With MAS: personal access tokens (MAS kept only their hashes), sessions
  from the client-credentials grant, and OAuth clients with a client secret
  (Tuwunel serves public clients only; they register again).
- Single sign-on links whose provider has no matching `identity_provider`,
  or whose external ID came from a claim that provider's `subject_claim`
  doesn't name.
- Rows Synapse stored malformed, each named in the report.

Unread counts come across as Synapse last computed them, but not the unread
message count of its experimental MSC2654, which Tuwunel doesn't keep.

## Differences clients may notice

The data comes across; these are places where Tuwunel itself behaves
differently from Synapse:

- `/notifications` marks an entry read by the room's or its thread's latest
  receipt, where Synapse took the user's latest receipt in the room, in any
  thread. It lists imported entries room by room in import order rather than
  interleaved by time.
- Ignored users: Tuwunel still lists their relations in `/relations` and
  `/threads`, where Synapse hides them, and answers `/relations` of an event
  of theirs with `M_UNKNOWN` (Synapse: `M_FORBIDDEN`). It counts their replies
  in a thread's count, and hides their public read receipts, which Synapse
  shows.
- An erased user's (GDPR-erased) messages are hidden from everyone, where
  Synapse still showed them to users who were in the room when they were
  sent.
- Thumbnails are always PNG; Synapse kept JPEG for JPEG images. Sizes match.
- A presence change reaches other servers with the next federation
  transaction, not on its own as Synapse sends it.
- Device names over federation: with `allow_device_name_federation` off (the
  default), other servers see each device's ID as its name; Synapse, with
  `allow_device_name_lookup_over_federation` off, sent no name at all.
