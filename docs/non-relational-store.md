# How the Hub stores its data

**In short:** the Hub keeps its data in one Azure Cosmos DB container; only the bytes of recordings,
screenshots and image downloads live in Azure Blob Storage. Each organization's data sits in a
partition of its own, so one organization's queries never read another's. There is no other database.

## Layout

- One container (`CK_COSMOS_CONTAINER`, default `hub`) in one database (`CK_COSMOS_DATABASE`, default
  `ckhub`), partitioned by `/pk` (`crates/ck-hub/src/cosmos_store/mod.rs`).
- Everything of one organization (sticks, heartbeats, events, contests, profiles, recording metadata, notes) is in the
  partition named by its organization id. A batch inside that partition is one transaction, which is how
  the Hub keeps related writes together.
- Accounts, sessions and the lookups by email, organization slug and token hash live outside the
  organization partitions, because they are read before the organization is known.
- Uniqueness comes from the document id: creating an id that already exists answers `409`. There is no
  unique-key policy on the container, because one cannot be changed after the container exists.

## Rules the code keeps

- **Isolation.** Cosmos DB has no row-level security to fall back on, so every organization read carries
  the organization's partition key. The shared store tests (`tests/it/store.rs`) check it on both the
  in-memory store and Cosmos DB.
- **Blocking calls.** The `Store` trait is synchronous. The Hub calls it from `spawn_blocking` threads and
  `CosmosStore` blocks on a small runtime of its own, so it must never be called from an async task.
- **Sign-in.** In Azure the Hub signs in with its managed identity (`AZURE_CLIENT_ID`), elsewhere with the
  developer tools (`az login`). Account keys are only for the local emulator, behind the `cosmos-emulator`
  cargo feature, which a release build never turns on.

How to connect and how to run the tests against the emulator: [configuration.md](configuration.md).
