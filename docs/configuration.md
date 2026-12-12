# Configuration

Every flag also has an environment variable where noted. See also [accounts](accounts.md) and [API](api.md).

- `--registry` is the file `ck-forge` writes. It holds every stick's secret, so keep it private. A
  stick added to it later is known without restarting the Hub.
- `--listen` (or `CK_LISTEN`) defaults to `127.0.0.1:8088`; the container image sets `0.0.0.0:8088`. A QEMU test machine reaches the host as `10.0.2.2`.
- `--cosmos-endpoint` (or `CK_COSMOS_ENDPOINT`) keeps the data in Azure Cosmos DB, for example
  `https://NAME.documents.azure.com:443/`. It needs `--cosmos-region` (`CK_COSMOS_REGION`, the Azure
  region the Hub runs in, like `West Europe`); `--cosmos-database` (`CK_COSMOS_DATABASE`, default
  `ckhub`) and `--cosmos-container` (`CK_COSMOS_CONTAINER`, default `hub`) name where the data is. The
  Hub signs in with the managed identity whose client id is in `AZURE_CLIENT_ID`, or, when that is not
  set, with the developer tools (`az login`). Without a Cosmos address the Hub does not start. Every `ck-hub` command that needs the data
  (`create-user`, `create-org`, `add-member`, `make-staff`, `revoke-staff`, `import-registry`) takes the
  same Cosmos settings. A build with the `cosmos-emulator` feature (local tests only, never a release)
  also reads `CK_COSMOS_KEY`, the account key of the local emulator. See [non-relational-store.md](non-relational-store.md)
  for how the data is laid out.
- `--mail console --public-url http://127.0.0.1:8088` (or `CK_MAIL` and `CK_PUBLIC_URL`) lets the Hub
  send mail, which sign-up and password reset need. `console` prints each mail, links included, to the
  terminal: use it on a developer's machine only. Without mail the two routes answer `503`.
- `--mail acs --public-url https://hub.example.org --mail-endpoint https://NAME.communication.azure.com
  --mail-from noreply@mail.example.org` (or `CK_MAIL`, `CK_PUBLIC_URL`, `CK_MAIL_ENDPOINT`,
  `CK_MAIL_FROM`) sends through Azure Communication Services Email. The sender must be an address of a
  domain verified in that service. The service's access key is read from the environment variable
  `CK_ACS_KEY` only, never from a flag, so it is not in a process list, and it is never logged. Mail is
  queued and sent from a background thread: a slow or unavailable Azure does not slow or fail a request,
  and a mail that cannot be sent is logged with its error (never its text) and dropped.
- Mail is answered at `--mail-reply-to` (or `CK_MAIL_REPLY_TO`), `support@contestkeeper.com` unless set:
  it is the Reply-To and the footer's contact. Set your own address, or an empty value for none.
  `--legal-url` (or `CK_LEGAL_URL`) adds links to the privacy notice and the terms to the mail, the sign-in and
  sign-up form, the side bar and the invitations.
- `--codeforces-contest ID --codeforces-organization SLUG` makes the Hub poll that Codeforces contest and match its
  submissions to the organization's stick events. It works anonymously; for a gym or group contest set
  `CK_CODEFORCES_KEY` and `CK_CODEFORCES_SECRET` (environment only, never logged or stored).
- `--vjudge-contest ID --vjudge-organization SLUG` (or `CK_VJUDGE_CONTEST` and `CK_VJUDGE_ORGANIZATION`) does the
  same for a VJudge contest. VJudge's status list is public, so no key is needed. A stick's VJudge submit is
  matched by its run id and by VJudge's own submit time, which the stick reads from VJudge, so the stick's clock
  does not matter. Contest numbers are kept apart per judge; `GET .../contests/{id}/submissions?judge=vjudge`
  is the VJudge contest view.
- `--refuse-untagged-signatures` (or `CK_REFUSE_UNTAGGED_SIGNATURES=true`) makes the Hub refuse a stick's report, heartbeat
  or event signed without the version 2 tag (`401`). Off by default, because sticks built before the tag sign
  without it; turn it on once every stick in the field is tagged. Chunk, status and completion requests of an
  upload have no tag and are not affected.
- `--log` adds one line per heartbeat, accepted or refused. It never holds a secret or a signature.


## Tests with Cosmos DB

The shared store tests always run on memory. They run on Cosmos DB too when the crate is built with the
`cosmos-emulator` feature and `CK_TEST_COSMOS_ENDPOINT` and `CK_TEST_COSMOS_KEY` are set, for example
against the local Linux emulator (its account key is public and the same for everyone):

```sh
docker run -d --name ck-cosmos-emu -p 127.0.0.1:8081:8081 -e PROTOCOL=http   mcr.microsoft.com/cosmosdb/linux/azure-cosmos-emulator:vnext-preview
CK_TEST_COSMOS_ENDPOINT=http://127.0.0.1:8081/ CK_TEST_COSMOS_KEY=C2y6yDjf5/R+ob0N8A7Cgv30VRDJIWEHLM+4QDU5DE2nQ9nDuVTqobD4b8mGGyPMbIZnqyMsEcaGQy67XIw/Jw==   cargo test --features cosmos-emulator
```

The emulator needs a short while to start accepting requests after `docker run` returns: wait until
`curl http://127.0.0.1:8081/` answers before running the tests.

Without the variables those tests print `skipped: ...` (run `cargo test --features cosmos-emulator -- --nocapture` to see it) and
pass. Set `CK_TEST_COSMOS_REQUIRED=1` to make a missing emulator a failure.
CI does that in the `cosmos` job of `.github/workflows/pr.yml`, which starts the emulator and fails when it does
not answer.

Events are append-only in the store, so every test uses ids no earlier run used.

