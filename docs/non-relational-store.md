# The Hub store on Cosmos DB

Status: done. The Hub runs on Cosmos DB and the PostgreSQL backend has been removed. What follows is the plan it was built from; the history mentions PostgreSQL.

Why: the dev Neon project hit its free compute limit because stick heartbeats keep it awake 24 hours a day. Budget: under $5 a month.
Status: proposal. Prices are from memory and must be checked before deciding.

## What exists

- `Store` trait in `crates/ck-hub/src/store/mod.rs`: about 80 synchronous methods, one in-memory implementation (`store/memory.rs`, 1470 lines) and one PostgreSQL implementation (`postgres_store/`, about 2400 lines, 19+ migrations).
- The trait already hides the database, so a new backend is a new `impl Store`, chosen by `CK_COSMOS_ENDPOINT` (Cosmos DB) or `CK_DATABASE_URL` (PostgreSQL). The routes, watchers and matcher do not change.
- About 35 places in the PostgreSQL code depend on a transaction or a uniqueness rule (`ON CONFLICT`, `FOR UPDATE`). These are the hard part: a document store has to rebuild each one.

## Options

| | Azure Cosmos DB (NoSQL, serverless or free tier) | Azure Table Storage |
|---|---|---|
| Cost at this size | Free tier (1000 RU/s, 25 GB, one per subscription) or cents | Cents |
| Atomic writes | Transactional batch inside one partition key | Entity group transaction inside one partition key |
| Unique rule (email, slug, enrolment code) | Unique key policy per partition, or a lookup document written in the same batch | A lookup row written in the same batch |
| Queries (lists, newest first, ranges) | Indexed, SQL-like | Only by partition and row key: needs hand-made index rows |
| Rust SDK | `azure_data_cosmos` (young, check its state) | Check that a maintained crate exists |
| Auth | Managed identity | Managed identity |

Recommendation: Cosmos DB, partitioned by organization. Most data is already scoped to one organization, so a batch inside that partition gives the atomicity the PostgreSQL code gets from transactions. Users, sessions and the email lookup live in their own partitions.

## Decided

1. Cosmos DB (NoSQL API), free tier first (provisioned, 1000 RU/s, 25 GB). Serverless later means a new account and a data copy: the app code is the same.
2. The `Store` trait stays synchronous. The Hub calls it from `spawn_blocking` threads, so `CosmosStore` owns a small runtime and blocks on it (the same shape as the PostgreSQL backend). It must never be called from an async task.
3. The dev data is disposable: start empty, no copy from Neon.
4. Uniqueness comes from document ids (a create of an existing id answers 409), not from a container unique-key policy, because that policy cannot be changed after the container exists. The infra PR (ck-infra #60) stays as it is.
5. Organization isolation has no database backstop here (PostgreSQL uses row-level security). The partition key is the organization id and every organization-scoped read carries it.
6. Sign-in: Azure AD (managed identity) in Azure. Account keys exist only for the local emulator, behind the `cosmos-emulator` cargo feature, which a release build must not enable.

## Still open

- Cross-organization reads (a user in several organizations, staff views) need a design: they cannot be one partition.
- A stick owned by a second organization: PostgreSQL refuses it with a global stick row. Here that belongs to the sticks group.
- Wiring: the Hub, `create-user`, `create-org`, `add-member`, `make-staff`, `revoke-staff` and `import-registry` choose Cosmos DB with `CK_COSMOS_ENDPOINT` (or `--cosmos-endpoint`), which needs `CK_COSMOS_REGION`; `CK_COSMOS_DATABASE` (default `ckhub`) and `CK_COSMOS_CONTAINER` (default `hub`) are optional. Sign-in is the managed identity of `AZURE_CLIENT_ID` when it is set, else the developer tools; a build with the `cosmos-emulator` feature also reads `CK_COSMOS_KEY`. Setting both `CK_DATABASE_URL` and `CK_COSMOS_ENDPOINT` is refused at start. Migrations, the row-security probe and the pool are skipped for Cosmos DB. `loadsim` talks to a running Hub over HTTP and needs no change; `dev/hub-dev.ps1` (not in git) can start the emulator image as an alternative to PostgreSQL.

## Steps, each its own PR

1. Decision record and this plan agreed.
2. Cosmos account in `ck-infra` (Terraform, free tier, managed identity role). Needs your approval to apply.
3. `cosmos_store` skeleton: connection, partition scheme, the first group of methods (heartbeats, events), with the shared store tests from `tests/it/store.rs` run against it. Done in the first PR into `epic/cosmos-store`.
4. Remaining groups: users and sessions, organizations and invitations, sticks and credentials, contests and profiles, recordings.
5. Switch the dev deployment, then remove PostgreSQL only after a release of running on Cosmos.

## Not decided here

Whether to keep PostgreSQL as a second backend. Keeping both doubles the tests but keeps local development easy.
