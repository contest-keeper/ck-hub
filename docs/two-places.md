# Flagging a stick that is in two places at once

**In short:** if someone copies a stick (or its secret) and runs both copies, the Hub may show the warning
"Possible copy: two machines are sending heartbeats as this stick at the same time." It appears when both copies run at the same
time with different boots (see the limits below). It does not block the stick: deciding what to do stays with the organizer.

## How the Hub notices

Every boot of a stick has its own `boot_id`. A reboot ends one boot before the next starts, so the time
from a boot's first heartbeat to its last never overlaps another boot of the same stick. A second machine
using the same secret has its own boot, and its times overlap.

When it builds the stick list, the Hub reads the boots heard from in the past five minutes
(`Store::boot_spans_of_sticks`, one query for all sticks). If two of them overlap (`a.first < b.last` and
`b.first < a.last`), the stick gets the warning (`two_places_warning` in `hub.rs`). The warning goes away
five minutes after one of the two stops.

## What it does not do

- It refuses no heartbeat and retires no credential: a wrong guess must not take a working stick offline
  during a contest.
- It cannot say where the second machine is: the Hub does not store client addresses.
- It does not catch a copy resumed from a snapshot of a running machine (same `boot_id`). Those heartbeats
  collide on sequence numbers instead. Sticks that swap their secret at every boot are also checked when
  the session starts ([signatures](https://github.com/contest-keeper/ck-protocol/blob/develop/docs/signatures.md)).
- The warning is not stored: it shows while the overlap is recent and then goes.
