# Migrating from Synapse

`tuwunel --import-synapse` moves a Synapse server into a new Tuwunel database.
The server keeps its name and signing key, so other servers see the same
server as before. Users keep their accounts, passwords, rooms and history,
including read receipts, unread and highlight counts, and notifications.
Logged-in clients stay logged in and keep their encryption keys and backups.

The import reads Synapse's database (PostgreSQL or SQLite) and
`homeserver.yaml`. If Synapse delegated logins to the Matrix Authentication
Service (MAS), it also reads MAS's database and config. It never writes to
Synapse's or MAS's databases.

This page is the runbook. The details are on these pages:

| Page | For |
|---|---|
| [Configuration](synapse-import-config.md) | Translating `homeserver.yaml`, settings that don't carry over, every refusal and warning and what to do |
| [Planning the cutover](synapse-import-planning.md) | Measured import times, media and S3, SQLite, Synapse workers |
| [Docker and matrix-docker-ansible-deploy](synapse-import-docker.md) | Building an image with the import, running it as a one-shot container, migrating an MDAD host |
| [After the import](synapse-import-results.md) | Verification, what stays behind, differences clients may notice |
| [Rolling back to Synapse](rolling-back-to-synapse.md) | Going back after Tuwunel has served |

## Requirements

- Synapse on database schema 84 to 96. Synapse 1.100 to 1.167 are tested.
  Upgrade an older Synapse first and let it finish its background updates.
- Synapse's database on PostgreSQL or SQLite. MAS's database is always
  PostgreSQL. For TLS to PostgreSQL, see
  [Configuration](synapse-import-config.md#postgresql-tls).
- Tuwunel from this repository, for the import and for serving afterwards:
  the image `ghcr.io/hexay/tuwunel-synapse-import` (see
  [Docker](synapse-import-docker.md#docker)), or `cargo build --release
  --features synapse_import`. Serving needs a build of this repository, with
  or without the feature. The official Tuwunel images can't check imported
  passwords until the importer is merged upstream: password logins fail
  while existing sessions keep working.
- Direct access to Synapse's database. A hosted Synapse without it can't use
  this import. For that case,
  [synapse-tuwunel-migration](https://github.com/underhax/synapse-tuwunel-migration)
  (a separate project) moves accounts over the client-server API, using each
  user's access token.
- A new, empty Tuwunel database.
- Enough memory for the largest room. A 2.6 GB Synapse database peaked at
  about 2.5 GB with the default four room workers (see
  [measured times](synapse-import-planning.md#measured-times)).

## Choosing a path

| Path | Downtime is | Use when |
|---|---|---|
| Plain import | The whole import, plus verify | Small servers, or a rehearsal showed the import fits the window |
| Media pre-sync, then plain import | The import without most of the media copy | A large media store |
| Shadow import, then delta | Only what changed since the shadow, plus verify | Large databases; PostgreSQL, or SQLite through a `.backup` copy |

Every path needs the same configuration and a rehearsal first.

## 1. Configure

1. Write a first Tuwunel config from Synapse's:

   ```text
   tuwunel --import-synapse homeserver.yaml --translate-synapse-config tuwunel.toml
   ```

   If Synapse runs with several `-c` files, pass `--import-synapse` once for
   each, in the same order.
2. Read the whole output file. Refusals and warnings are at the top, and
   `database_path` is only a placeholder. Set what
   [Configuration](synapse-import-config.md) says must be set by hand.
3. With single sign-on, add Tuwunel's callback URI to each identity
   provider's allowed redirect URIs now. Synapse's callback URI doesn't carry
   over (see
   [`identity_provider`](synapse-import-config.md#settings-to-set-by-hand)).
4. Make Synapse's media store, signing key and appservice registration files
   available at the paths `homeserver.yaml` gives. Either copy or mount them
   there, or pass one more YAML file, last, that points at them (see
   [Configuration](synapse-import-config.md#synapse-config-files)).

## 2. Rehearse

Rehearse while Synapse is still running. Use a copy of its database (`pg_dump`,
a snapshot, or for SQLite `sqlite3 homeserver.db ".backup copy.db"`), or the
live PostgreSQL database:

```text
tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
  --synapse-db postgresql://synapse@localhost/synapse_copy \
  --import-dry-run --import-report report.json --import-verify
```

With MAS, add `--mas-db postgresql://mas@localhost/mas --mas-config
mas-config.yaml`. To keep passwords off the command line, set the database
URLs in `TUWUNEL_SYNAPSE_DB` and `TUWUNEL_MAS_DB` instead.

`--import-dry-run` imports into a throwaway database next to the real one and
deletes it afterwards, also when the run fails. It checks that media files exist but doesn't copy them.

Read the report:

- `warnings`: settings that don't carry over ([what to do](synapse-import-config.md#warnings)).
- `skipped`: data that won't come across ([what stays behind](synapse-import-results.md#what-stays-behind)).
- The counts: data that will.
- The run time plus `media_copy_estimate_secs`: the downtime a plain import
  needs ([details](synapse-import-planning.md#estimating-from-a-rehearsal)).
- `incomplete` and `error`: a run that failed still writes the report, with
  `incomplete: true`, the error that stopped it, and what it got through.

Fix every refusal now. Some problems only occur while Synapse is running:
other connected clients, queued incoming federation events and unfinished
background updates. Against a live database these are warnings in a dry run
or shadow import, but refusals at cutover. Partial-state rooms are always
refused: let Synapse finish joining them first.

## 3a. Cut over: plain import

1. Stop Synapse, all its workers, and MAS. Wait for their database
   connections to close.
2. Run the import:

   ```text
   tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
     --synapse-db postgresql://synapse@localhost/synapse --import-report report.json \
     --import-verify --import-verify-report verify.json
   ```

   For SQLite, use `--synapse-db /var/lib/synapse/homeserver.db`.
3. Check `verify.txt`, the summary written next to `verify.json`. Any
   mismatch makes the run exit with an error (see
   [Verifying](synapse-import-results.md#verifying-the-import)).
4. Start Tuwunel normally. Point the reverse proxy for the client API and
   federation at Tuwunel instead of Synapse.

Bad data in a single event doesn't stop the import: the event is imported
without the part that can't apply, or skipped, and the report lists it.

If the import stops partway (for example a crash, a full disk or a lost
database connection), the error names the room it stopped in, if any, and
the report is still written, with `incomplete: true` and that error. Fix the
cause and run the same command with `--import-resume`. It reruns the first
unfinished phase and continues from there.

## 3b. Cut over: shadow, then delta

While Synapse is serving:

1. Optionally, pre-sync media with `--import-media-only`. You can repeat this
   (see [Media](synapse-import-planning.md#media)). The shadow import copies
   media too.
2. Shadow-import into the database Tuwunel will use:

   ```text
   tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
     --synapse-db postgresql://synapse@localhost/synapse --import-shadow
   ```

   For SQLite, shadow-import a `.backup` copy. The shadow import refuses a
   file Synapse is using.

   The shadow import reads one consistent snapshot and records how far
   Synapse's streams had got. If it stops partway, run the same command with
   `--import-resume`, or go straight to the delta.

   Tuwunel refuses to start on this database until the delta has finished,
   as it does after any import that stopped partway: anything it served would
   diverge from Synapse. `--serve-unfinished-import` overrides this, for
   inspecting a copy. Only builds with the `synapse_import` feature enforce
   this, so don't start a build without it until the delta has finished.

At cutover:

3. Stop Synapse, its workers and MAS.
4. Run the same command with `--import-delta` instead of `--import-shadow`,
   plus `--import-verify --import-verify-report verify.json`. For SQLite,
   point it at the real file, not the copy. If the delta stops partway, run
   it again.
5. Check `verify.txt`. If you used `--import-verify-delta`, copy Tuwunel's
   database now, for the full verification below.
6. Start Tuwunel and switch the reverse proxy.

The delta imports only the events Tuwunel doesn't hold yet and the rooms
created since the shadow. It also re-applies everything else Synapse changed:
devices, logins and logouts, claimed keys, delivered to-device messages,
account flags, passwords, profiles, push rules, key backups, SSO links,
appservices, invites, tags, aliases, directory listings, media and account
data.

### When the delta refuses

The delta refuses, before writing anything, when it can't carry a change over:

- a room was deleted or purged since the shadow;
- a user was erased since the shadow;
- Synapse backfilled events into the middle of a room's history, outside the
  gaps the shadow reserved there;
- Synapse backfilled more than 32,768 events into one gap.

The report's `history_gaps` lists the reserved gaps. Events backfilled into a
gap fill it, and history from before a room's oldest event is prepended.

After a refusal, start Synapse again and import into a new database.

A delta killed while it fills a gap or prepends history finishes when run
again. An event it can't store is reported once.

### Shortening verification at cutover

After a delta, `--import-verify` checks everything. To shorten the downtime,
add `--import-verify-delta`. It checks only the rooms the delta imported
into, and every other domain in full. Notifications are checked only in
those rooms; notifications from before the shadow are matched by who is
listed where. Each room the delta enters costs memory in proportion to its
notification count (see
[Measured times](synapse-import-planning.md#measured-times)).

Then, before Tuwunel's first start, run a full `--import-verify-only` on the
copy taken in step 5. On a copy taken after Tuwunel has started, everything
Tuwunel has done since shows up as a difference: delivered to-device
messages, read notifications, used pushers and registration tokens (see
[Verifying](synapse-import-results.md#verifying-the-import)).

Before Tuwunel has served, backing out just means starting Synapse again. The
shadow and delta imports never write to Synapse.

## 4. After the cutover

### Federation

Other servers carry on as before. At its first start, Tuwunel contacts every
server it shares a room with. This ends any backoff those servers started
while Synapse was down, so they send what they held back without waiting for
their next retry.

Read receipts and presence that Synapse already sent aren't sent again. A
to-device message Synapse already received from a server isn't delivered
twice when that server retries it.

### Signing keys

Tuwunel keeps the signing keys Synapse had fetched from other servers, and
every key in Synapse's signing key file and `old_signing_keys`, so past
events still verify.

A key that is only in `old_signing_keys` must have an `expired_ts` later
than every event it signed. From room version 5, other servers refuse events
signed after a key's expiry. The import warns about each key whose
`expired_ts` is too early. A dry run or shadow import shows this warning
before cutover. Fix it before the import: the import writes `expired_ts`
once, and after a finished import only a new import into an empty database
changes it.

To replace the signing key later, put the new key at `signing_key_path` and
set `federation.signing_key_rotate`. Tuwunel then publishes the old key as
expired, and a rollback report names the change.

### Clients

Clients open across the cutover carry on. Their next `/sync` sends Synapse's
`since` token, which Tuwunel can't read, so Tuwunel answers with a full sync.
Every room restarts its timeline, and every peer's device list is marked
changed, so encryption picks up devices added in the meantime. Sliding sync
connections start over the same way. Messages and room keys queued for a
device while it was offline are delivered.

History pagination tokens from Synapse keep working. The import records
where Synapse placed each event, and `/messages` resolves Synapse's tokens
against that record. It costs about 30 bytes per imported event.

### Checks and cleanup

Before the first start, run `integrity check` to look for inconsistencies in
Tuwunel's own database
([how](synapse-import-results.md#checking-tuwunels-own-database)).

Keep Synapse's database, untouched, until you are satisfied with the
migration. To go back, see
[Rolling back to Synapse](rolling-back-to-synapse.md).

## With MAS: keep its hostname

Clients that logged in through MAS know MAS's address. Element X and Element
Web 1.12.24 or newer find Tuwunel through the homeserver and need nothing
more. Older Element Web sessions, and any tab left open across the cutover,
keep using MAS's hostname. Keep that hostname served by Tuwunel, for example
with nginx:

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

Older Element Web never forgets the address it logged in with. Keep this
proxy until those clients have upgraded or logged in again.
