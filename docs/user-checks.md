# Checks that need a person

**In short:** these checks write to Azure or need an organizer login, so a person runs them by hand. Each one
says what to do and what you should see. Hub and resource names are
the develop ones; see `docs/azure.md` in ck-infra.

## 1. Recordings round trip

Needs an organizer login on `https://hub-dev.contestkeeper.com` and one enrolled develop stick (or a test tool
that signs like a stick).

1. Log in, open a stick, and start a recording on it. The stick calls `POST /api/v1/recordings`, then
   `PUT /api/v1/recordings/{id}/chunks/{n}` (the Hub signs a Put Block link) and `.../complete` (Put Block List).
2. In the dashboard open the recording: it must play (a read link). Open a new private window to be sure the link,
   not your session, grants access; it must stop working after its short lifetime.
3. Delete the recording in the dashboard (Delete) and confirm the blob is gone:

   ```bash
   az storage blob list --account-name ckhubdevdl10lhs --container-name recordings --auth-mode login --query "[].name" -o tsv
   ```

4. Retention: leave a recording older than the Hub's retention period and check it is removed (`CK_RECORDING_RETENTION_DAYS`, 30 days unless set). If any step answers `403` with
   `AuthorizationPermissionMismatch` or `AuthenticationFailed`, see "If links are refused" in [storage-identity.md](storage-identity.md).

## 2. Image downloads

Log in as an organizer, open the manifest link and the source-offer link of the current image
(`/download/image/{id}` and `/download/image/{id}/source-offer`). Both must answer for a logged-in organizer and the
image download must start.

The page `/download/image` lists only the newest image of each family and profile (a normal release beats a
development build, then the higher version wins); older images sit under "Older versions". `/api/v1/images` still returns
every image, with `"latest": true` on the shown ones.

## 3. Capacity on Azure (needs the owner's cost approval)

The simulator registers fake sticks in the Hub's database and sends load for 30 minutes per level. It costs
database and container CPU time, and a bigger container costs more, so the owner approves the run first.

1. Get the owner's approval first ( a larger container is a ck-infra change, merged and deployed by the
   pipeline).
2. Generate the registry and push it with an organizer account into a throwaway organization of the develop Hub
   (`POST /api/v1/orgs/{slug}/sticks`, or `ck-forge registry push`):

   ```bash
   cargo run --release --example loadsim -- registry --sticks 500 --out registry.json
   ```

3. Cost control. Azure reports cost hours or days late, so keep the run small instead of watching the bill:
   read the resource group's accumulated cost before the first level (the baseline). The run cost is a later
   reading minus that baseline. Read it before each level, once during it (at about 15 minutes) and after it,
   and stop when the run cost plus 1 USD would pass the approved budget. Scale nothing up during the run and
   never run more than 2.5 hours in total, because readings can lag. Read the cost again after the cleanup and
   once more 72 hours later. Do not stop `loadsim` with Ctrl+C: it prints
   its table only when a level ends. Run each level for 30 minutes and keep the printed table:

   ```bash
   cargo run --release --example loadsim -- run --hub https://hub-dev.contestkeeper.com --registry registry.json --minutes 30
   ```

   Use a registry of 100, 300 and 500 sticks in turn. Watch the Container App CPU in the Azure portal (Metrics:
   CPU usage) during the run.
4. Replace the tables in `docs/capacity.md` with the Azure numbers. If CPU is the limit, raise `hub_cpu` in ck-infra for
   contest days, or let contest mode do it (`contest_mode_enabled` in ck-infra).
5. Delete the throwaway organization's sticks afterwards (archive then delete in the dashboard).
