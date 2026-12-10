# Checks that need a person (Azure writes, organizer login, cost approval, secrets)

A session may only read Azure. These are the steps left for someone signed in. Hub and resource names are
the develop ones; see `docs/azure.md` in ck-infra.

## Already checked read-only (2026-11-24, `az ... show/list`, `curl`)

- The develop Container App has no `CK_DOWNLOAD_KEY`, has `CK_DOWNLOAD_ACCOUNT=ckhubdevdl10lhs`, `AZURE_CLIENT_ID`
  and a user-assigned identity. Its log says `storage links are signed with the managed identity` and both
  storage self-tests answer `404` (the signature was accepted).
- The identity `id-ckhubdev-10lhs` has exactly: Storage Blob Delegator on the account, Storage Blob Data Reader on
  `downloads`, Storage Blob Data Contributor on `recordings`, Key Vault Secrets User on the vault.
- `GET /download/forge` redirects to a signed blob link and that link answers `200`.
- The database firewall has only the four `app-outbound-N` rules (one address); there is no `0.0.0.0` rule.
- `max_replicas` is 1 (login lockouts are still per replica; see `docs/replicas.md`).
- Not set: blob soft delete (`deleteRetentionPolicy` is off) and no lifecycle policy, so "retention" below means
  the Hub's own retention of recordings, not the storage account's.

## 1. Recordings round trip (G4 and real Azure writes)

Needs an organizer login on `https://hub.dev.contestkeeper.com` and one enrolled develop stick (or a test tool
that signs like a stick).

1. Log in, open a stick, and start a recording on it. The stick calls `POST /api/v1/recordings`, then
   `PUT /api/v1/recordings/{id}/chunks/{n}` (the Hub signs a Put Block link) and `.../complete` (Put Block List).
2. In the dashboard open the recording: it must play (a read link). Open a new private window to be sure the link,
   not your session, grants access; it must stop working after its short lifetime.
3. Delete the recording in the dashboard (Delete) and confirm the blob is gone:

   ```bash
   az storage blob list --account-name ckhubdevdl10lhs --container-name recordings --auth-mode login --query "[].name" -o tsv
   ```

4. Retention: leave a recording older than the Hub's retention period and check it is removed (see the retention
   setting in `docs/two-places.md` / the recordings design). If any step answers `403` with
   `AuthorizationPermissionMismatch` or `AuthenticationFailed`, see step 5 of "Checking it on develop" in `docs/storage-identity.md`.

## 2. G4 acceptance

Log in as an organizer, open the manifest link and the source-offer link of the current image
(`/download/image/{id}` and `/download/image/{id}/source-offer`). Both must answer for a logged-in organizer and the
image download must start.

The page `/download/image` lists only the newest image of each family and profile (a normal release beats a
development build, then the higher version wins); older images sit under "Older versions". `/api/v1/images` still returns
every image, with `"latest": true` on the shown ones.

## 3. Capacity on Azure (needs C7 cloud-cost approval)

The simulator registers fake sticks in the Hub's database and sends load for 30 minutes per level. It costs
database and container CPU time, and the container may need more than 0.25 vCPU, which is what C7 approves.

1. Approve C7 first (the owner decides; a larger container is a ck-infra change, merged and deployed by the
   pipeline).
2. Generate the registry and push it with an organizer account into a throwaway organization of the develop Hub
   (`POST /api/v1/orgs/{slug}/sticks`, or `ck-forge registry push`):

   ```bash
   cargo run --release --example loadsim -- registry --sticks 500 --out registry.json
   ```

3. Cost control: follow the cost rules in `docs/next-steps.md` section 2 (baseline reading before the first level, run cost = reading minus baseline, stop when the run cost plus 1 USD would pass the approved 5 USD, checked before each level, once during it and after it; never more than 2.5 hours in total; no scaling during the run; reconcile after cleanup and again after 72 hours). Then run each level for 30 minutes and keep the printed table:

   ```bash
   cargo run --release --example loadsim -- run --hub https://hub.dev.contestkeeper.com --registry registry.json --minutes 30
   ```

   Use a registry of 100, 300 and 500 sticks in turn. Watch the Container App CPU in the Azure portal (Metrics:
   CPU usage) during the run.
4. Replace the tables in `docs/capacity.md` with the Azure numbers. If CPU is the limit, raise `cpu` in ck-infra for
   contest days (next-steps list in `docs/capacity.md`).
5. Delete the throwaway organization's sticks afterwards (archive then delete in the dashboard).

## 4. `RELEASE_PLEASE_TOKEN`

`.github/workflows/release.yml` passes `secrets.RELEASE_PLEASE_TOKEN` to the shared release-please workflow. Without it
release PRs cannot be opened by the workflow. Create a fine-grained personal access token (or a GitHub App token) that
can read and write contents and pull requests on the repository, then store it yourself; never paste it in a chat or a
file:

```bash
gh secret set RELEASE_PLEASE_TOKEN --repo contest-keeper/ck-hub
```

Repeat for each repository whose release workflow uses it.

## 5. What the contest flags mean, and what they do not prove

A flag is a reason for a person to look, never a verdict. The Hub sees only what the sticks report and what the
judge shows. Each flag appears on the contest page and in the jury report (HTML, CSV and JSON).

Handle flags (from the sticks' login and submission events and the judge's list of submitters):

| Flag | It means | It does not prove |
|---|---|---|
| `handle_not_on_any_stick` | The judge shows a submission by a handle that no stick in the contest logged in as or submitted from. Listed under "Submissions not from a stick". | Cheating. The contestant may have used a stick whose report never arrived, or a second account of their own. |
| `second_handle` | A stick logged in or submitted as a handle other than the first one it was bound to. | That two people used it. A mistyped login, or a contestant who switched account, looks the same. |
| `handle_on_two_sticks` | The same bound handle is on two sticks of the contest. | Which stick was the real one. It may be a swap, a replacement stick, or two people on one account. |
| `bound_handle_submits_elsewhere` | The judge shows submissions by the bound handle with no matching stick report. | That they came from another device. The stick may have been offline or lost the report. |
| `no_login` | The stick sent heartbeats during the contest but reported no login. | That nobody used it. The login may have happened outside the contest's window or the event was lost. |

The first handle a stick logs in with or submits as during the contest window becomes its bound handle and is
never changed by a later login. A stick that reported neither has no bound handle, so the handle flags that need
one cannot be raised for it.

Scope notes shown on the contest page:

- On a public Codeforces round the judge lists the whole world, so `handle_not_on_any_stick` is raised only for
  handles that were seen on a stick in an earlier contest of the organisation. The page says so ("Public round: only
  handles seen on a stick in this or an earlier contest are checked"). Private contests, gyms and VJudge contests
  check every submitter.
- When two contests of the organisation share one judge round with overlapping windows, the Hub cannot tell whose
  submitters they are, so unknown handles are listed without a flag.
- "The judge refused" means the Hub could not read the participants, so the checks that need the judge's list are
  not made. Flags taken from the sticks' own events (for example `second_handle`) still appear. No flag is not the
  same as nobody being flagged.
- Kilonova and other judges the Hub cannot read show only what the sticks saw.

Stick flags (`network_change`, `fingerprint_change`, `lost_events`, `queue_full`, `fallback`, `reboot`,
`boot_churn`) describe the stick's own behaviour. Each one can have an innocent cause, such as a venue Wi-Fi change
or a power loss, and none of them says anything about who was typing.

The optional names CSV (`handle,name[,team]`, uploaded by an admin on the contest card) only puts a name next to a
handle on the contest page and in the report. The organiser types it, so it is self-declared: it proves nothing
about who used a handle, and no flag depends on it. A name that starts with `=`, `+`, `-` or `@` is shown with a
leading apostrophe in the CSV report so a spreadsheet does not run it. The names are deleted with the contest.
