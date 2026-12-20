# Why the Hub runs as one copy

**In short:** some of the Hub's state (login lockouts, rate limits, Forge sign-in codes, the stick registry file)
lives only in the memory of the running process. Two copies would each have their own, so the Hub runs as exactly
one copy until all of it moves into the database.

The Hub runs as one copy (`max_replicas = 1` in ck-infra). Moving the login lockouts into the store
would not be enough to raise it, so that change was not made on its own: half of the state would
then be shared and half not.

State that lives only in the memory of one Hub process:

| What | Where | What goes wrong with two copies |
|---|---|---|
| Every windowed count: login lockouts, mail limits, per-source request limits, and the per-minute limits for heartbeats, commands, signing, enrolment and chunks | `limiter.rs` `Limiter`, held in `accounts.rs` `Accounts.limiter` | Each copy counts separately: an attacker gets the limit once per copy. A restart or a deploy also starts every count again. |
| Codes Keeper Forge trades for a session | `accounts.rs` `forge_codes` | A code issued by one copy is unknown to the other, so the trade fails. |
| Keeper Forge pairings waiting for an answer | `accounts.rs` `forge_pairings` | A pairing started on one copy is unknown to the other, so the answer or the poll fails. Lost at every restart too (10 minutes). |
| The stick registry | `hub.rs` `registry`, read from `registry.json` on disk | Each copy has its own file. |
| Judge result cache | `hub.rs` `judged` | Only a cost, not a fault. |

Everything else (sticks, events, heartbeats, users, sessions, recordings metadata) is in the store
already and is safe to share.

To go beyond one replica, one change has to move all of the rows above that matter (limits, forge
codes, the registry) into the store, with tests on both store backends. Until then the Container App
keeps `max_replicas = 1`. The 500-stick capacity run in [capacity.md](capacity.md) was done with one copy.
