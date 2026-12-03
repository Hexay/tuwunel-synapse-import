# Migrating from Synapse

`tuwunel --import-synapse` moves a Synapse server into a new Tuwunel database,
keeping its server name and signing key. Users keep their accounts,
passwords, rooms and history, with their read receipts, unread and highlight
counts and notification lists. Logged-in clients stay logged in and keep their
encryption keys and backups. Other servers see the same server as before.

It reads Synapse's database (PostgreSQL or SQLite) and `homeserver.yaml`, and, for a
Synapse that delegated logins to the Matrix Authentication Service (MAS),
MAS's database and config too. Synapse's databases are only read.

This page is the runbook. The details live beside it:

| Page | For |
|---|---|
| [Configuration](synapse-import-config.md) | Translating `homeserver.yaml`, settings that don't carry over, every refusal and warning and what to do |
| [Planning the cutover](synapse-import-planning.md) | Measured import times, media and S3, SQLite, Synapse workers |
| [Docker and matrix-docker-ansible-deploy](synapse-import-docker.md) | An image with the import, the one-shot container, an MDAD host |
| [After the import](synapse-import-results.md) | Verification, what stays behind, differences clients may notice |
| [Rolling back to Synapse](rolling-back-to-synapse.md) | Going back after Tuwunel has served |

## Requirements

- A Synapse on database schema 84 to 95 (1.100 to 1.164 are tested).
  Upgrade an older Synapse first, and let it finish its background updates.
- Synapse's database, on PostgreSQL or SQLite. MAS's database is always
  PostgreSQL. For TLS to PostgreSQL see
  [Configuration](synapse-import-config.md#postgresql-tls).
- A Tuwunel built with the `synapse_import` feature, which the published
  images leave out: `cargo build --release --features synapse_import`, or a
  custom image (see [Docker](synapse-import-docker.md#docker)). Only the
  import needs the feature. Serve afterwards with any build of the same
  version.
- Access to Synapse's database files or server. On a hosted Synapse without
  it, this import can't run;
  [synapse-tuwunel-migration](https://github.com/underhax/synapse-tuwunel-migration)
  (a separate project) moves accounts over the client-server API with each
  user's token instead.
- A new, empty Tuwunel database, and memory for the largest room: a 2.6 GB
  Synapse database peaked at about 2.5 GB in a release build (see
  [measured times](synapse-import-planning.md#measured-times)).

## Choosing a path

| Path | Downtime is | Use when |
|---|---|---|
| Plain import | The whole import, plus verify | Small servers, or a rehearsal showed the import fits the window |
| Media pre-sync, then plain import | The import without most of the media copy | A large media store |
| Shadow import, then delta | Only what changed since the shadow, plus verify | Large databases; PostgreSQL, or SQLite through a `.backup` copy |

All three need the same configuration and a rehearsal first.

## 1. Configure

Write a first Tuwunel config from Synapse's:

```text
tuwunel --import-synapse homeserver.yaml --translate-synapse-config tuwunel.toml
```

Pass `--import-synapse` once per `-c` Synapse runs with, in the same order.
Read the whole output: refusals and warnings head the file, and
`database_path` is a placeholder. Then follow
[Configuration](synapse-import-config.md) for what must be set by hand. With
single sign-on, add Tuwunel's callback URI to each identity provider's
allowed redirect URIs now: Synapse's doesn't carry over (see
[`identity_provider`](synapse-import-config.md#settings-to-set-by-hand)).

Copy or mount Synapse's media store, signing key and any appservice
registration files where `homeserver.yaml` says they are, or pass one more
YAML file, last, that points at them (see
[Configuration](synapse-import-config.md#synapse-config-files)).

## 2. Rehearse

Rehearse with Synapse still running, against a copy of its database
(`pg_dump`, a snapshot, or for SQLite `sqlite3 homeserver.db ".backup copy.db"`),
or against the live PostgreSQL database:

```text
tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
  --synapse-db postgresql://synapse@localhost/synapse_copy \
  --import-dry-run --import-report report.json --import-verify
```

The database URLs can instead be given in `TUWUNEL_SYNAPSE_DB` and
`TUWUNEL_MAS_DB`, keeping passwords off the command line. With MAS, add
`--mas-db postgresql://mas@localhost/mas --mas-config mas-config.yaml`.

`--import-dry-run` imports into a throwaway database beside the real one and
deletes it afterwards; media files are checked for, not copied. Read the
report:

- `warnings`: what the config can't carry over ([what to do](synapse-import-config.md#warnings));
- `skipped`: everything that won't come across ([what stays behind](synapse-import-results.md#what-stays-behind));
- the counts: what will;
- the run's length plus `media_copy_estimate_secs`: the downtime a plain
  import needs ([details](synapse-import-planning.md#estimating-from-a-rehearsal)).

Fix every refusal now. Against a live database, what only a running Synapse
causes (other clients connected, unfinished background updates, partial-state
rooms) is a warning in a dry run and a refusal at cutover.

## 3a. Cut over: plain import

1. Stop Synapse, all its workers, and MAS. Wait for their database
   connections to close.
2. Import:

   ```text
   tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
     --synapse-db postgresql://synapse@localhost/synapse --import-report report.json \
     --import-verify --import-verify-report verify.json
   ```

   For SQLite, `--synapse-db /var/lib/synapse/homeserver.db`.
3. Check `verify.txt`: any mismatch makes the run exit with an error (see
   [Verifying](synapse-import-results.md#verifying-the-import)).
4. Start Tuwunel normally, and point the reverse proxy for the client API
   and federation at it in place of Synapse.

If the import stops partway (a crash, a full disk), fix the cause and run the
same command with `--import-resume` added: it reruns the first unfinished
phase and continues from there.

## 3b. Cut over: shadow, then delta

While Synapse serves:

1. Optionally pre-sync media (`--import-media-only`, repeatable; see
   [Media](synapse-import-planning.md#media)). The shadow copies media too.
2. Shadow-import into the database Tuwunel will use:

   ```text
   tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
     --synapse-db postgresql://synapse@localhost/synapse --import-shadow
   ```

   It reads one consistent snapshot and records how far Synapse's streams had
   got. A shadow that stopped partway is finished by the same command with
   `--import-resume`, or by the delta. Tuwunel refuses to start on this
   database until the delta has finished, as it does on any import that
   stopped partway: anything it served would diverge from Synapse.
   `--serve-unfinished-import` overrides that, for inspecting a copy. Only a
   build with the `synapse_import` feature checks this, so don't start a
   build without it until the delta has finished.
   For SQLite, shadow-import a `.backup` copy: the shadow refuses a live file.

At cutover:

3. Stop Synapse, its workers and MAS.
4. Run the same command with `--import-delta` in place of `--import-shadow`
   (against the real file, for SQLite), plus `--import-verify
   --import-verify-report verify.json`. The delta imports only events Tuwunel
   doesn't hold and rooms created since, and re-applies everything else
   Synapse changed: devices, logins and logouts, claimed keys, delivered
   to-device messages, account flags, passwords, profiles, push rules, key
   backups, SSO links, appservices, invites, tags, aliases, directory
   listings, media and account data. If it stops partway, run it again.
5. Check `verify.txt`. With `--import-verify-delta`, copy Tuwunel's
   database now, for the full verification below. Then start Tuwunel and
   switch the reverse proxy.

The delta refuses, before writing anything, when it can't carry a change
over: a room deleted or purged since the shadow, a user erased since, or
Synapse backfilling events into the middle of a room's history outside the
gaps the shadow reserved there, or more than 32,768 into one gap
(`history_gaps`; what lands in one fills it, and history from before a
room's oldest event is prepended). Start Synapse again and import into a
new database. A delta killed while it fills a gap or prepends history
finishes when run again; an event it can't store is reported once. Verify after a delta is a full pass;
add `--import-verify-delta` to check only the rooms the delta imported into
(every other domain is still checked whole, but notifications only in those
rooms, the ones from before the shadow by who is listed where; a room the
delta enters costs memory by its notification count, see
[Measured times](synapse-import-planning.md#measured-times)), and run a full
`--import-verify-only` later on the copy taken in step 5, before Tuwunel's
first start: on a copy taken after it, everything Tuwunel has done since
(to-device messages delivered, notifications read, pushers and registration
tokens used) shows as a difference (see
[Verifying](synapse-import-results.md#verifying-the-import)).

Before Tuwunel has served, backing out is only starting Synapse again: the
shadow and delta never write to Synapse.

## 4. After the cutover

Other servers carry on as before. At its first start Tuwunel contacts every
server it shares a room with, which ends any backoff a server started while
Synapse was down, so each sends what it held back without waiting for its
next retry. Tuwunel keeps the signing keys Synapse had fetched from other
servers, and every key in Synapse's signing key file and `old_signing_keys`,
so past events still verify. A key that is only in `old_signing_keys` must
have an `expired_ts` later than every event it signed: from room version 5,
other servers refuse events signed after a key's expiry, and the import
warns about each key whose `expired_ts` comes too early. Fix it before the
import (a dry run or a shadow import gives the warning first): the import
writes `expired_ts` once, so after a finished import only a new import into
an empty database changes it. Read receipts and
presence Synapse already sent aren't sent again, and a to-device message
Synapse took from a server isn't delivered twice when that server retries
it. To replace the signing key later, put the new key at
`signing_key_path` and set `federation.signing_key_rotate`: the old key is
then published as expired, and a rollback report names the change.

Clients open across the cutover carry on. Their next `/sync` sends Synapse's
`since` token, which Tuwunel can't read, so it answers with a full sync from
the start: every room restarts its timeline, and every peer's device list is
marked changed so encryption picks up devices added meanwhile. Sliding sync
connections start over the same way. Messages and room keys queued for a
device while it was away are delivered. History pagination tokens from Synapse
keep working: the import records where Synapse placed each event and
`/messages` resolves Synapse's tokens against that, about 30 bytes per
imported event.

Before the first start, `integrity check` also looks for inconsistencies
inside Tuwunel's own database ([how](synapse-import-results.md#checking-tuwunels-own-database)).

Keep Synapse's database, untouched, until you are satisfied. Going back is
[Rolling back to Synapse](rolling-back-to-synapse.md).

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
