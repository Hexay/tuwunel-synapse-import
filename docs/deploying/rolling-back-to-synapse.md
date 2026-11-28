# Rolling back to Synapse

After [`--import-synapse`](migrating-from-synapse.md), Synapse's database is
untouched, so going back means starting Synapse on it again. Anything that
happened on Tuwunel in between is lost to Synapse, and some of it breaks
sessions or encryption unless handled first. Decide early: every hour on
Tuwunel adds messages Synapse will never have.

## Before cutting over

- Keep Synapse's database (and MAS's) exactly as the import read it. Don't
  start Synapse on it "just to check".
- Set a go/no-go deadline (for example the first day) and a short list of
  checks: the import's verification passed, logins and sync work in your main
  clients, bridges receive events, federation with your main peers works.
- Keep the old reverse-proxy config at hand, so switching back is one change.

Before Tuwunel's first start (after a dry run, a shadow, a delta or a plain
import), nothing needs undoing: start Synapse again. Tuwunel has handed out
no keys and rotated no tokens yet.

## Assessing a rollback

Stop Tuwunel, then, with the same configs the import used:

```text
tuwunel -c tuwunel.toml --import-synapse homeserver.yaml \
  --synapse-db postgresql://synapse@localhost/synapse \
  --import-rollback-report rollback.json
```

It opens Tuwunel's database read-only, reads Synapse's, and writes:

| In `rollback.json` | What it means on Synapse |
|---|---|
| `refreshed_sessions` | Tuwunel rotated the device's Synapse refresh token. The SQL gives Synapse Tuwunel's current access token for the device (`tokens_carried_back` counts them) and drops the device's old Synapse tokens, so the client stays signed in until that token expires (`authentication.access_token_ttl`, a week by default). Its next refresh then fails: Synapse accepts only refresh tokens of its own `syr_` shape, with a checksum, and Tuwunel's aren't, so the client is logged out then |
| `removed_sessions` | Signed out (or deleted) on Tuwunel, but still signed in on Synapse |
| `new_sessions` | Signed in on Tuwunel only: logged out on Synapse |
| `new_users` | Registered on Tuwunel only: gone on Synapse |
| `claimed_one_time_keys` | One-time keys Tuwunel handed out. Synapse would hand them out again, and messages encrypted with a reused key can't be decrypted |
| `used_fallback_keys` | Fallback keys Tuwunel handed out, which Synapse still has as unused |
| `signing_key` | Set when Tuwunel rotated the server's signing key (`signing_key_rotate`). Peers can verify the events Tuwunel signed with its new key only while Synapse serves that key, and peers that cached Tuwunel's key list now hold Synapse's key as expired |

and `rollback.sql` beside it, which deletes the claimed one-time keys from
Synapse, marks the used fallback keys used and writes back the refreshed
sessions' access tokens, in one transaction. The SQL holds live access tokens:
it is written readable by its owner only; delete it once applied. With MAS,
add `--mas-db` and `--mas-config` as for the import; refreshed sessions are then
MAS's, and no token is written back.

## Rolling back

1. Stop Tuwunel.
2. Run the assessment above and read the report.
3. Apply the SQL to Synapse's database:
   `psql postgresql://synapse@localhost/synapse -f rollback.sql`, or for
   SQLite `sqlite3 homeserver.db < rollback.sql`. Keys whose IDs hold a
   backslash are left out of the SQL and named in the JSON: delete those by
   hand.
4. If the report has a `signing_key`, copy Tuwunel's `signing_key_path` file
   over Synapse's `signing_key_path`, so Synapse signs with
   `signing_key.tuwunel_key_id`. Then add each entry of
   `signing_key.old_signing_keys` to `old_signing_keys` in homeserver.yaml,
   with its `key` and `expired_ts`.
5. Start Synapse (and MAS) and point the reverse proxy back at it.
6. Tell the users in `new_sessions` to sign in again, those in
   `refreshed_sessions` that they will have to within the token lifetime, and
   those in `new_users` that their accounts are gone.

The fixture tests this end to end on PostgreSQL and SQLite: after Tuwunel has
served (refreshed a session, logged in, handed out a device's one-time keys
and then its fallback key), the SQL is applied and Synapse started on the
result. Synapse access tokens and passwords still work, Synapse hands out
none of the claimed keys again and reports the fallback key used, and it
takes and syncs new messages. The refreshed session keeps working on Synapse
with the access token Tuwunel gave it, its old Synapse token no longer does,
and Synapse refuses Tuwunel's refresh token. What breaks is what the report
lists: the sessions made on Tuwunel are signed out, and the messages sent on
Tuwunel aren't there.

Not recoverable by the report: messages, state changes, receipts and account
data written on Tuwunel; media uploaded to it; room keys backed up on it. Other
servers also hold events Tuwunel signed with the server's key that Synapse
never stored. They don't break Synapse, but they are holes in its history:
those rooms' timelines on Synapse lack them, and Synapse fetches them from
peers only when something references them.
