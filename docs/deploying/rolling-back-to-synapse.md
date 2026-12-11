# Rolling back to Synapse

[`--import-synapse`](migrating-from-synapse.md) only reads Synapse's
database, so going back means starting Synapse on it again. Anything that
happened on Tuwunel in the meantime is lost to Synapse, and some of it
breaks sessions or encryption unless you handle it first. Decide early:
every hour on Tuwunel adds messages that Synapse will never have.

## Before cutting over

- Keep Synapse's database (and MAS's, if you use it) exactly as the import
  read it. Don't start Synapse on it "just to check".
- Set a go/no-go deadline, such as the end of the first day, and a short
  list of checks: the import's verification passed, logins and sync work in
  your main clients, bridges receive events, and federation with your main
  peers works.
- Keep the old reverse-proxy config at hand, so switching back is one
  change.

If Tuwunel has not started yet (after a dry run, a shadow or delta import,
or a plain import), there is nothing to undo: start Synapse again. Tuwunel
has not handed out keys or rotated tokens.

## Assessing a rollback

Stop Tuwunel. Then run, with the same configs the import used:

```text
tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
  --synapse-db postgresql://synapse@localhost/synapse \
  --import-rollback-report rollback.json
```

This opens Tuwunel's database read-only, reads Synapse's database, and
writes two files.

`rollback.json` lists what a rollback affects:

| In `rollback.json` | What it means on Synapse |
|---|---|
| `refreshed_sessions` | Tuwunel rotated the device's Synapse refresh token. The SQL gives Synapse the device's current Tuwunel access token (`tokens_carried_back` counts these) and removes its old Synapse tokens. The client stays signed in until that access token expires (`authentication.access_token_ttl`, one week by default). Its next refresh then fails, because Synapse accepts only its own `syr_` refresh tokens, and the client is logged out. |
| `removed_sessions` | Signed out or deleted on Tuwunel, but still signed in on Synapse. |
| `new_sessions` | Signed in on Tuwunel only. Logged out on Synapse. |
| `new_users` | Registered on Tuwunel only. Gone on Synapse. |
| `claimed_one_time_keys` | One-time keys Tuwunel handed out. Synapse would hand them out again, and messages encrypted with a reused key can't be decrypted. |
| `used_fallback_keys` | Fallback keys Tuwunel handed out, which Synapse still has as unused. |
| `signing_key` | Present when Tuwunel rotated the server's signing key (`signing_key_rotate`). Peers can verify events Tuwunel signed with its new key only while Synapse serves that key, and peers that cached Tuwunel's key list now see Synapse's key as expired. |

`rollback.sql`, written beside it, runs in one transaction. It:

- deletes the claimed one-time keys from Synapse;
- marks the used fallback keys as used;
- writes back the access tokens of refreshed sessions.

The SQL contains live access tokens. It is readable by its owner only;
delete it once applied.

With MAS, add `--mas-db` and `--mas-config` as for the import. Refreshed
sessions are then MAS sessions, and no access token is written back.

## Rolling back

1. Stop Tuwunel.
2. Run the assessment above and read the report.
3. Apply the SQL to Synapse's database, with Synapse still stopped:
   - PostgreSQL: `psql postgresql://synapse@localhost/synapse -f rollback.sql`
   - SQLite: `sqlite3 homeserver.db < rollback.sql`

   Keys and sessions whose IDs contain a backslash are left out of the SQL,
   with a comment for each. Delete those keys by hand; they are listed in
   the JSON.
4. If the report has a `signing_key` entry, copy Tuwunel's
   `signing_key_path` file over Synapse's `signing_key_path`, so Synapse
   signs with `signing_key.tuwunel_key_id`. Then add each entry of
   `signing_key.old_signing_keys` to `old_signing_keys` in
   `homeserver.yaml`, with its `key` and `expired_ts`.
5. Start Synapse (and MAS), and point the reverse proxy back at it.
6. Tell users:
   - in `new_sessions`, to sign in again;
   - in `refreshed_sessions`, that they will have to sign in again within
     the access token lifetime;
   - in `new_users`, that their accounts are gone.

This procedure has been tested end to end on PostgreSQL and SQLite. After
Tuwunel had served (refreshed a session, accepted a new login, and handed
out a device's one-time keys and then its fallback key), the SQL was
applied and Synapse started on the result. Synapse access tokens and
passwords still worked. Synapse handed out none of the claimed keys again,
reported the fallback key as used, and accepted and synced new messages.
The refreshed session kept working with the access token Tuwunel had given
it, its old Synapse token stopped working, and Synapse refused Tuwunel's
refresh token. Only what the report lists broke: sessions created on
Tuwunel were signed out, and messages sent on Tuwunel were missing.

The rollback can't recover:

- messages, state changes, receipts and account data written on Tuwunel;
- media uploaded to Tuwunel;
- room keys backed up on Tuwunel.

Other servers also hold events that Tuwunel signed with the server's key,
which Synapse never stored. They don't break Synapse, but they leave gaps
in those rooms' timelines. Synapse fetches them from peers only when
something references them.
