# Synapse import: after the import

Part of [Migrating from Synapse](migrating-from-synapse.md).

## Verifying the import

`--import-verify` compares Synapse's database with what Tuwunel now holds,
after the import (or delta) and before Tuwunel starts. To verify later
(before Tuwunel has run, since anything it does afterwards shows up as a
difference), use `--import-verify-only` in place of it: that opens Tuwunel's
database read-only and imports nothing. Both read Synapse's database in a
read-only transaction, so neither database is written. To verify while
Tuwunel serves, run `--import-verify-only` on a copy of Tuwunel's database
taken before its first start.

It checks, Synapse against Tuwunel, in both directions (so a stale device,
token or event left by a shadow import shows as a mismatch):

- users (and their deactivated, erased, admin, locked and suspended flags), profiles,
  devices, and that each device's access token still signs in as it;
- device keys, cross-signing keys, one-time key counts, unused fallback
  keys, key backup versions and their key counts;
- each room's version and directory listing; its whole timeline, in the
  order clients page it; its current state, entry by entry; its joined,
  invited and knocking members, including invites from other servers to rooms
  this server isn't in, and its users' knocks on them (an invite or knock
  that ended on Synapse must not be pending on Tuwunel); and its forward
  extremities;
- in depth, for a sample of each room's events: the stored event against
  Synapse's (or its redaction, where Synapse has a redaction for it or the
  sender was erased), that its reference hash still gives its event ID, that
  its hashes and signatures re-verify against the keys either server holds
  (nothing is fetched), and that its whole auth chain is stored;
- email addresses bound to accounts, with the times they were validated and
  added; registration tokens, with their uses and limits;
- each device's queue of to-device messages (room keys sent while it was
  offline), message by message in order;
- aliases, account data, room tags, push rules, filters, pushers (and the
  device each belongs to), read receipts, the `/notifications` list, and
  local media (for a sample, byte for byte), read from `media_store_path` or
  the `synapse_media` storage provider as the import reads it.

With `--import-delta --import-verify --import-verify-delta`, the per-room
checks (version, listing, timeline, state, members, extremities and the deep
sample) cover only the rooms the delta imported into, listed in the report's
`delta_room_ids`; the summary counts the rooms it left unchecked. A change
the delta can't see in a room it didn't enter, such as history purged since
the shadow, then goes unnoticed until a full verification, so copy Tuwunel's
database before its first start and run a full `--import-verify-only` on the
copy.

Registration tokens are checked one way only: Tuwunel's only listing of its
tokens deletes the expired ones as it goes, and verify writes nothing.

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
exit with an error. Events signed by a server whose key neither database
holds are counted as unverifiable. The import, verify and rollback reports
name users, devices and rooms, so they are written readable by their owner
only (mode 0600).

## Checking Tuwunel's own database

Verify compares the two servers; Tuwunel's integrity checks look for
inconsistencies inside Tuwunel's database alone (index entries without their
rows, and the like). Run them once after the import, before the first start:

```bash
tuwunel -c tuwunel.toml --maintenance --execute "integrity check" --execute "server shutdown"
```

or later as `!admin integrity check` in the admin room. Each check prints
`clean` or what it found; `!admin integrity list` names them. A finding is
worth reporting with the import's report and verify summary.

End maintenance with `server shutdown`, and stop Tuwunel with SIGTERM, never
`kill -9`. While any task holds a batch of writes open, Tuwunel defers
writing its write-ahead log for every task, and flushes it when the last
batch closes and at shutdown. A `kill -9` while a long batch is still open
loses the writes made during it, other tasks' included.

## What stays behind

Pending invites from other servers, and your users' knocks on their rooms,
come across with the room preview Synapse showed. Rooms users forgot stay
forgotten, status messages are kept (everyone shows offline until their
client syncs again), and Synapse's cache of other servers' media is carried
over, so media from servers that are gone still loads. Delayed events Synapse
hadn't sent yet (MatrixRTC leave events, mostly) keep their IDs and due times:
one already overdue is sent when Tuwunel starts. So is what Synapse hadn't
finished sending: each bridge registered from Synapse's files gets the events
it hadn't confirmed, once and in order within each room
(`appservice_backlog`), a transaction Synapse had sent but not had confirmed
resent whole under Synapse's transaction ID, as Synapse would have retried
it. The events inside such a transaction go out in Tuwunel's queue order
(by room), not necessarily Synapse's order within it. A bridge in Tuwunel's
own config gets none of it, even under the same ID. Other servers get the
to-device messages queued for them (`to_device_outbound`). Devices keep the
time and address Synapse last saw them at. A session caught mid-refresh (Synapse
issued new tokens the client never used) keeps both generations, as Synapse
did: the replaced refresh token still refreshes until the client uses an
access token of the new generation, and is refused after that.

The report lists each of these it finds:

- Events Tuwunel can't store: old-room events with floats in their content,
  and rooms on a version Tuwunel doesn't support. Events Synapse rejected are
  counted (`rejected`), not imported: Tuwunel would treat them as accepted.
- Gaps in the middle of a room's history (`history_gaps`), which Tuwunel
  fills from the room's servers when a client pages back across one, as
  Synapse does (see below).
- Open third-party (email) invites: Tuwunel can't redeem them when the
  address is bound to an account, so invite those users again.
- Phone numbers (Tuwunel binds email only), per-user rate limit overrides,
  and event, room and user reports.
- Email pushers Tuwunel can't mail, for want of SMTP or because the address
  isn't on the account. Imported notifications are never mailed: a pusher
  mails only what arrives after its first start.
- Pushers whose session wasn't imported (it was signed out, or its device
  row is gone): the app registers its pusher again at its next sign-in.
- User types (`bot`, `support`) and acceptance of the privacy policy
  (`consent_version`), counted: Tuwunel has neither, so those users import as
  ordinary users, and its `registration_terms` ask only at registration.
- Media protected from quarantine (`safe_from_quarantine`), counted: Tuwunel
  has no quarantine. Quarantined files themselves are left out, one line
  each: Tuwunel can't block a file, so serving it would undo the quarantine.
  With `media.allow_legacy` on, media Synapse served only over authenticated
  media is counted too, since Tuwunel then serves it without a login.
- Restrictions Tuwunel has no exact equivalent for, mapped to the closest one:
  a shadow-banned user is suspended (they can read, but their sends fail
  visibly), and a user awaiting registration approval is locked until an
  admin unlocks them. Approval counts only where Synapse enforced it
  (`experimental_features.msc3866` with `enabled` and
  `require_approval_for_new_accounts`); otherwise Synapse let such users log
  in, and so does Tuwunel.
- Guests, the server-notices user (Tuwunel sends no server notices) and local
  room members without an account: each becomes a deactivated account, counted
  as `reserved`, so nobody can register the name and inherit its messages.
- Deactivations Synapse hadn't finished, whose users may still be in rooms.
- Synapse's cache of remote users' devices (`device_lists_remote_cache`),
  counted. Tuwunel keeps no copy of other servers' device keys and asks
  their server on every key query, so while a server is unreachable its
  users' devices and cross-signing keys can't be found: sessions that already
  know them keep encrypting to them, but a device signed in after the move
  sees none, and can't verify them, until that server is back. Synapse's copy
  of remote users' cross-signing keys is imported, so your users'
  verification of remote users carries over.
- The latest events Synapse hadn't sent other servers: they catch up from
  the next event they receive.
- Device list updates Synapse hadn't sent other servers, counted. The import
  marks every room member's devices as changed, so other servers are told to
  fetch your users' device lists again when Tuwunel first starts.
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

A delta doesn't carry these changes made after the shadow, and verify
doesn't flag them: deleted registration tokens, rooms unblocked, and room
keys deleted from a backup version that still exists. Where they matter,
repeat them on Tuwunel. (The delta brings the notification list up to
Synapse's, so ones Synapse deleted since the shadow are gone.)

## For your users

- *Will I lose my encrypted messages?* No. Devices stay logged in with their
  keys, room keys sent to a device while it was offline are still delivered,
  and key backups carry over, so whatever a device could decrypt before it
  can decrypt after. A new login restores keys from the backup, as on
  Synapse.
- *Do I have to log in again?* No, unless your session used a refresh token
  and the server is rolled back to Synapse afterwards.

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
- Only `/messages` accepts Synapse's pagination tokens; `/context`,
  `/relations` and threads take Tuwunel's own.
- History Synapse never fetched in the middle of a room (a gap it left
  behind a backward extremity) is fetched from the room's servers when a
  client pages back to it, as Synapse would; the import report lists each
  such gap under `history_gaps`. Up to 32768 events fit in each gap. One
  page fills at most two gaps and spends at most 20 seconds on them; a gap
  no server could fill is tried again a minute later, then at doubling
  intervals up to a day. A redaction of an event in a gap applies once the
  event arrives. A user
  who left a federated room and rejoins it after the import still doesn't
  get what was sent while they were away: Tuwunel backfills only before a
  room's oldest event.
- A sliding sync client still holding Synapse's `pos` gets `M_UNKNOWN_POS`
  and starts its connection again, which also makes it refetch the device
  lists of everyone it tracks.
- A public room's summary in a space's `/hierarchy` leaves `join_rule` out,
  which the spec reads as public. Rooms, order and children (with
  `max_depth` and `suggested_only` too) match Synapse's.
