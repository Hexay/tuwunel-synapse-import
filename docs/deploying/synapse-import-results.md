# Synapse import: after the import

Part of [Migrating from Synapse](migrating-from-synapse.md).

## Verifying the import

Verification compares Synapse's database with what Tuwunel now holds. It
writes to neither database.

- `--import-verify` runs it right after the import (or delta), before
  Tuwunel starts.
- `--import-verify-only` runs it on its own, later. It opens Tuwunel's
  database read-only and imports nothing.

Verify before Tuwunel's first start: anything Tuwunel does once it runs
shows up as a difference. To verify while Tuwunel serves, copy its database
before the first start and run `--import-verify-only` on the copy.

Every check runs in both directions, so a stale device, token or event left
by a shadow import shows up as a mismatch. It checks:

- users and their flags (deactivated, erased, admin, locked, suspended),
  profiles, devices, and that each device's access token still signs in as
  that device;
- device keys, cross-signing keys, one-time key counts, unused fallback keys,
  and key backup versions with their key counts;
- for each room: its version and directory listing, its whole timeline in the
  order clients page it, its current state entry by entry, its forward
  extremities, and its joined, invited and knocking members. This includes
  invites from other servers to rooms this server isn't in, and your users'
  knocks on such rooms. An invite or knock that ended on Synapse must not be
  pending on Tuwunel;
- for a sample of each room's events, in depth: the stored event matches
  Synapse's (or its redaction, where Synapse redacted it or the sender was
  erased), its reference hash still gives its event ID, its hashes and
  signatures verify against keys either server already holds (nothing is
  fetched), and its whole auth chain is stored;
- email addresses bound to accounts, with the times they were validated and
  added;
- registration tokens, with their uses and limits;
- each device's queue of to-device messages (room keys sent while it was
  offline), message by message, in order;
- aliases, account data, room tags, push rules, filters, pushers (and the
  device each belongs to), read receipts, the `/notifications` list, and
  local media. A sample of media files is compared byte for byte, read from
  `media_store_path` or the `synapse_media` storage provider, as the import
  read them.

Registration tokens are checked one way only. Tuwunel's only way to list its
tokens also deletes the expired ones, and verification writes nothing.

### Verifying only the delta's rooms

With `--import-delta --import-verify --import-verify-delta`, the per-room
checks (version, listing, timeline, state, members, extremities and the
in-depth sample) cover only the rooms the delta imported into. The report
lists them in `delta_room_ids`, and the summary counts the rooms left
unchecked. Every other check still runs in full, except that notifications
are checked only for the delta's rooms.

This misses changes the delta can't see in rooms it didn't enter, such as
history purged since the shadow. Copy Tuwunel's database before its first
start and run a full `--import-verify-only` on the copy afterwards.

### Sampling

| Option | Effect | Default |
| --- | --- | --- |
| `--import-verify-sample N` | Events per room checked in depth, and media files compared byte for byte. `0` checks every one. | `32` |
| `--import-verify-seed S` | Picks the sample. The same seed checks the same events on a rerun. | `tuwunel` |

Everything else is checked in full. Verification streams the data, so its
memory use doesn't grow with history.

### The verification report

The summary goes to the log. `--import-verify-report verify.json` also
writes it as JSON, with a `verify.txt` summary beside it.

- Each domain shows its count on both sides, how many matched, and how many
  were excused.
- Rows the import reported as not imported (a malformed row, an event
  Tuwunel can't store, a quarantined file, a private read receipt on an
  event that wasn't imported) are excused, not counted as missing.
- Every mismatch is listed with what it concerns. Any mismatch makes the run
  exit with an error.
- Events signed by a server whose key neither database holds are counted as
  unverifiable, and those servers are named.

The import, verification and rollback reports name users, devices and rooms.
They are written readable by their owner only (mode 0600).

## Checking Tuwunel's own database

Verification compares the two servers. Tuwunel's integrity checks look for
inconsistencies inside Tuwunel's database alone, such as index entries
without their rows. Run them once after the import, before the first start:

```bash
tuwunel -c tuwunel.toml --maintenance --execute "integrity check" --execute "server shutdown"
```

You can also run `!admin integrity check` in the admin room later.
`!admin integrity list` names the checks. Each check prints `clean` or what
it found. If one finds something, report it along with the import report and
the verification summary.

Always end maintenance with `server shutdown`, and stop Tuwunel with SIGTERM,
never `kill -9`. While a large batch of writes is open, Tuwunel delays
flushing its write-ahead log for all writes, and flushes when the batch
closes or at shutdown. A `kill -9` during such a batch loses everything
written meanwhile, including other tasks' writes.

## What stays behind

Most of Synapse's state comes across, including some things that are easy to
miss:

- Pending invites from other servers, and your users' knocks on other
  servers' rooms, keep the room preview Synapse showed.
- Forgotten rooms stay forgotten.
- Status messages are kept. Everyone shows as offline until their client
  syncs again.
- Synapse's cache of other servers' media is carried over, so media from
  servers that no longer exist still loads.
- Devices keep the time and address Synapse last saw them at.
- A session caught mid-refresh (Synapse issued new tokens the client hasn't
  used yet) keeps both generations, as on Synapse. The old refresh token
  works until the client uses an access token of the new generation.
- Delayed events Synapse hadn't sent yet (mostly MatrixRTC leave events) keep
  their IDs and due times. Any already overdue is sent when Tuwunel starts.

What Synapse hadn't finished sending is also queued for Tuwunel's first
start:

- **Appservices (bridges).** Each appservice registered from Synapse's
  registration files gets the events Synapse hadn't had confirmed, once each
  and in order within each room. The report counts them as
  `appservice_backlog`.
  - A transaction Synapse sent but never had confirmed is resent whole under
    Synapse's transaction ID, as Synapse would have retried it. An appservice
    that already processed it drops it as a retry. Events inside it go out in
    Tuwunel's queue order (by room), which may differ from Synapse's order.
  - Events Synapse hadn't yet put in a transaction go out under new IDs.
  - If a transaction contains an event the import didn't store, its other
    events go out under a new ID, and the report says so.
  - An appservice registered in Tuwunel's own config gets none of this, even
    under the same ID.
- **To-device messages for other servers.** These are sent as Synapse would
  have sent them, counted as `to_device_outbound`.
- **Device list updates for other servers.** Synapse's unsent updates are
  counted in the report. Tuwunel doesn't need them: the import marks every
  room member's devices as changed, so other servers are told to fetch your
  users' device lists again at the first start.

### What the report lists

The import report lists each of the following it finds. Most entries are in
`skipped`, one line per item or a count per kind.

**Events and rooms**

- Events Tuwunel can't store: old-room events with floats in their content,
  and rooms on a version Tuwunel doesn't support.
- Events Synapse rejected are counted (`rejected`), not imported. Tuwunel
  would treat them as accepted.
- Thread replies whose root can't hold their thread are imported as plain
  messages. The root may be missing (Synapse purged, rejected or soft-failed
  it, or holds only an outlier of it), in another room, a state event, or
  itself part of a relation. Each reply gets one line, such as `<room> event
  <reply>: its thread root <root> is not in the timeline, so it was imported
  as a plain message`, and `orphan_thread_replies` counts them. A reply a
  failed run appended is still listed after `--import-resume`. A root that
  only comes later in the room's history still gets its replies.
- Events imported without one of their effects because of their own data,
  one line each (`imported without one of its effects`): for example a
  redaction Tuwunel refuses to apply (see
  [below](#differences-clients-may-notice)), a member event whose profile
  fields don't parse, which keeps only its membership, or one whose user ID
  isn't valid.
- Gaps in the middle of a room's history (`history_gaps`). Tuwunel fills
  them from the room's servers when a client pages back across one, as
  Synapse does (see [below](#differences-clients-may-notice)).
- Latest events Synapse hadn't sent to other servers. Those servers catch up
  with the next event they receive.
- Events due to expire (MSC2228). Tuwunel won't delete them.
- Room retention policies. Tuwunel doesn't purge old messages.
- Thread subscriptions (MSC4306).
- Sticky events (MSC4354). They are imported, but stay sticky only until
  their hour is up.
- Rooms published in appservice network directories. Bridges can publish
  them again, or publish them in the public directory.
- Admin tasks Synapse hadn't finished, such as room deletions and history
  purges. Run them again in Tuwunel's admin room.
- Server announcement rooms (experimental in Synapse 1.165 and later). They
  import as plain rooms: only their members see them, and nothing manages
  their state.

**Accounts**

- Guests, the server-notices user (Tuwunel sends no server notices), and
  local room members without an account. Each becomes a deactivated account,
  counted as `reserved`, so nobody can register the name and inherit its
  messages.
- Deactivations Synapse hadn't finished. Those users may still be in rooms.
- User types (`bot`, `support`) and acceptance of the privacy policy
  (`consent_version`), counted. Tuwunel has neither, so these users import as
  ordinary users. Tuwunel's `registration_terms` apply only at registration.
- Restrictions with no exact Tuwunel equivalent, mapped to the closest one:
  - A shadow-banned user is suspended. They can still read, but their sends
    fail visibly.
  - A user awaiting registration approval is locked until an admin unlocks
    them. This applies only where Synapse enforced approval
    (`experimental_features.msc3866` with `enabled` and
    `require_approval_for_new_accounts`). Otherwise Synapse let such users
    log in, and so does Tuwunel.
- Users of an LDAP auth module. They have no password on Tuwunel and can't
  log in until Tuwunel's `[global.ldap]` is enabled.
- Per-user rate limit overrides and per-user experimental features.
- Account expiry dates (`account_validity`). Tuwunel doesn't expire accounts.
- Event, room and user reports.

**Email, phone and identity servers**

- Phone numbers. Tuwunel binds email addresses only.
- Open third-party (email) invites. Tuwunel can't redeem them when the
  address is bound to an account, so invite those users again.
- Identity server bindings. Tuwunel doesn't talk to identity servers, so
  removing an address or deactivating an account leaves the binding in place.
  Remove it at the identity server if needed.

**Pushers**

- Email pushers Tuwunel can't send mail for, because SMTP isn't configured
  or the address isn't on the account. Imported notifications are never
  emailed: a pusher only emails what arrives after Tuwunel's first start.
- Pushers whose session wasn't imported (it was signed out, or its device is
  gone). The app registers its pusher again at its next sign-in.
- Disabled pushers.

**Encryption**

- Synapse's cache of remote users' devices (`device_lists_remote_cache`),
  counted. Tuwunel keeps no copy of other servers' device keys and asks
  their server on every key query. While a server is unreachable, its users'
  devices and cross-signing keys can't be found. Sessions that already know
  them keep encrypting to them, but a device signed in after the move sees
  none and can't verify them until that server is back. Synapse's copy of
  remote users' cross-signing keys is imported, so your users' verification
  of remote users carries over.

**Media**

- Media protected from quarantine (`safe_from_quarantine`), counted. Tuwunel
  has no quarantine.
- Quarantined files are left out, one line each. Tuwunel can't block a file,
  so serving it would undo the quarantine.
- With `media.allow_legacy` on, media Synapse served only over authenticated
  media is counted, because Tuwunel then serves it without a login.
- Cached remote media whose file was already missing from Synapse's media
  store, counted. Tuwunel fetches it again on demand. Remote thumbnails are
  generated again.

**Single sign-on and MAS**

- Single sign-on links whose provider has no matching `identity_provider`,
  or whose external ID came from a claim that the provider's `subject_claim`
  doesn't name.
- With MAS:
  - personal access tokens (MAS kept only their hashes), so their owners must
    create new ones;
  - sessions from the client-credentials grant;
  - OAuth clients with a client secret. Tuwunel serves public clients only,
    so these must register again;
  - passwords hashed with a scheme Tuwunel can't verify. Reset those
    passwords.

**Malformed data**

- Rows Synapse stored malformed, each named in the report.

### Unread counts

Unread counts come across as Synapse last computed them. The unread message
count of Synapse's experimental MSC2654 is not kept.

### What a delta doesn't carry

A delta doesn't carry these changes made after the shadow import, and
verification doesn't flag them:

- deleted registration tokens;
- rooms unblocked;
- room keys deleted from a backup version that still exists.

Where they matter, repeat them on Tuwunel. Notifications are handled: the
delta brings the notification list up to date with Synapse's, so ones
Synapse deleted since the shadow are gone.

## For your users

- *Will I lose my encrypted messages?* No. Devices stay logged in with their
  keys, room keys sent to a device while it was offline are still delivered,
  and key backups carry over. Whatever a device could decrypt before, it can
  decrypt after. A new login restores keys from the backup, as on Synapse.
- *Do I have to log in again?* No, unless your session used a refresh token
  and the server is later rolled back to Synapse.
- *Can I log in with my old password?* Yes, with your username. Tuwunel
  doesn't support logging in with an email address.

If password logins fail while existing sessions keep working, the server is
running an official Tuwunel image, which can't check imported passwords yet.
Serve with this repository's build instead (see
[Docker](synapse-import-docker.md#docker)). Passwords then work again,
except for users who already reset theirs.

## Differences clients may notice

The data comes across. These are places where Tuwunel itself behaves
differently from Synapse:

- **`/notifications`.** An entry is marked read by the latest receipt in its
  room or thread. Synapse used the user's latest receipt in the room, in any
  thread. Imported entries are listed room by room in import order, not
  interleaved by time.
- **Ignored users.** Tuwunel still lists their relations in `/relations` and
  `/threads`, where Synapse hides them. `/relations` on one of their events
  returns `M_UNKNOWN` (Synapse: `M_FORBIDDEN`). Their replies count towards a
  thread's reply count, and their public read receipts are hidden, where
  Synapse shows them.
- **Thread roots.** `/threads` lists only roots in the room itself that are
  neither state events nor part of a relation themselves (MSC3440). Synapse
  also listed a state event, a thread reply, or an event of another room
  that a reply in the room named as its root. Those replies are served as
  plain messages.
- **Edits of a redacted message.** `/relations` still lists them, where
  Synapse lists none. Clients show the message as redacted either way: the
  edit isn't bundled into it.
- **Redacted server ACLs.** Tuwunel doesn't apply a redaction of an
  `m.room.server_acl` event whose redacted form would deny every server, so
  the event keeps its content. Synapse applied it. The redaction itself is
  imported, and the report names it. (Neither applies a redaction of the
  room's `m.room.create` event.)
- **Erased users.** A GDPR-erased user's messages are hidden from everyone.
  Synapse still showed them to users who were in the room when they were
  sent.
- **Thumbnails** are always PNG. Synapse kept JPEG for JPEG images. Sizes
  match.
- **Presence.** A presence change reaches other servers with the next
  federation transaction, rather than on its own as Synapse sends it.
- **Device names over federation.** With `allow_device_name_federation` off
  (the default), other servers see each device's ID as its name. Synapse,
  with `allow_device_name_lookup_over_federation` off, sent no name at all.
- **Pagination tokens.** Only `/messages` accepts Synapse's tokens.
  `/context`, `/relations` and threads take Tuwunel's own.
- **History gaps.** History Synapse never fetched in the middle of a room (a
  gap behind a backward extremity) is fetched from the room's servers when a
  client pages back to it, as on Synapse. The import report lists each gap
  under `history_gaps`.
  - Each gap holds up to 32768 events.
  - One page fills at most two gaps and spends at most 20 seconds on them.
  - A gap no server could fill is retried after a minute, then at doubling
    intervals up to a day.
  - A redaction of an event in a gap applies once the event arrives.
  - A user who left a federated room and rejoins it after the import still
    doesn't get what was sent while they were away. Tuwunel backfills only
    before a room's oldest event.
- **Sliding sync.** A client still holding Synapse's `pos` gets
  `M_UNKNOWN_POS` and restarts its connection. It also refetches the device
  lists of everyone it tracks.
- **Space hierarchy.** A public room's summary in `/hierarchy` leaves out
  `join_rule`, which the spec reads as public. Rooms, order and children
  (including with `max_depth` and `suggested_only`) match Synapse's.
