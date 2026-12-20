# How many sticks one Hub takes

**In short:** the target is a contest of **up to 500 sticks** on one Hub. On a developer PC the Hub handled
500 simulated sticks with replies in about 25 ms, using about 0.3 of a CPU core. Those numbers were measured
on the old PostgreSQL store, before the Hub moved to Cosmos DB, and never on Azure. Measure again before you
rely on them.

## What was measured (2026-11-19, PostgreSQL, developer PC)

`crates/ck-hub/examples/loadsim.rs` (a test tool, not shipped) runs N simulated sticks. Each has its own secret,
sends a signed heartbeat every 15 s and a network event of 20 requests every 10 s.

| Sticks | Messages per second | Heartbeat reply p50 / p99 | Errors | Hub CPU | Hub memory |
|---|---|---|---|---|---|
| 300 | 50 | 24 / 46 ms | 0 | 0.18 core | 17 MB |
| 500 | 83 | 25 / 55 ms | 11, all in the simulator (it ran out of local ports) | 0.30 core | 14 MB |

What it showed:

- At 500 sticks the limit is CPU, not memory.
- With the in-memory store the Hub used only 0.08 core for 500 sticks: signing, JSON and HTTP are cheap. Most
  of the cost was the database path.
- Per-message logging costs nothing measurable.

## What it means for Azure

- The Hub container has 0.5 vCPU by default (`hub_cpu` in ck-infra), above the 0.3 core measured here. For
  a bigger contest, raise it, or turn on contest mode (`contest_mode_enabled`), which makes the Hub bigger only
  around contests.
- If CPU is still short, halve the load: a heartbeat every 30 s and an event every 20 s.
- The Hub runs as one copy ([replicas.md](replicas.md)).

## How to repeat

```text
cargo build --release --bin ck-hub --example loadsim
loadsim registry --sticks 500 --out registry.json
ck-hub --registry registry.json --listen 127.0.0.1:8099 --cosmos-endpoint ... --cosmos-region ...
loadsim run --hub http://127.0.0.1:8099 --registry registry.json --minutes 30
```

Measure the Hub's CPU and memory from outside (Task Manager, `docker stats`). The simulator opens a new
connection per message, so on Windows a long run can run out of local ports. For a run on the develop Hub, see
[user-checks.md](user-checks.md), section 3.
