<p align="center">
  <img src="docs/brand/logo.svg" width="96" height="96" alt="Keeper Hub logo">
</p>

<h1 align="center">Keeper Hub</h1>

Keeper Hub is the Contest Keeper server. Sticks report to it, organizers watch their contest on it, and
it follows the judge (Codeforces, vJudge) to flag submissions that did not come from a contest machine.
It is for contest organizers, and for whoever runs the server for them.

<p align="center">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-b7410e?style=flat-square&logo=rust">
  <img alt="Linux container, Azure" src="https://img.shields.io/badge/Linux%20container%20%C2%B7%20Azure-2f7bf5?style=flat-square">
  <img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-3a3a3a?style=flat-square">
  <img alt="Status: work in progress" src="https://img.shields.io/badge/status-work%20in%20progress-d69e2e?style=flat-square">
  <a href="https://github.com/contest-keeper/ck-hub/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/contest-keeper/ck-hub?style=flat-square"></a>
  <a href="https://coderabbit.ai"><img alt="Reviewed by CodeRabbit" src="https://img.shields.io/coderabbit/prs/github/contest-keeper/ck-hub?style=flat-square&label=Reviewed%20by%20CodeRabbit&logo=coderabbit"></a>
<a href="https://sonarcloud.io/project/overview?id=contest-keeper_ck-hub"><img alt="Quality gate" src="https://img.shields.io/sonar/quality_gate/contest-keeper_ck-hub?server=https%3A%2F%2Fsonarcloud.io&style=flat-square&logo=sonarcloud"></a>
</p>

<p align="center">
  <a href="#run">Run it</a> &middot;
  <a href="#how-it-fits">How it fits</a> &middot;
  <a href="docs/api.md">API</a> &middot;
  <a href="https://github.com/contest-keeper/ck-infra">Deploy</a> &middot;
  <a href="https://github.com/contest-keeper">Contest Keeper</a>
</p>

<p align="center">
  <img src="docs/images/hub-sticks.jpg" width="100%" alt="The Sticks page of Keeper Hub: five sticks, four online and one offline, each with its team, room, last seen time and submission count">
  <br>
  <sub>The page organizers watch, from a Hub run locally on the Cosmos DB emulator, with an account and sticks added for the picture. All data is made up.</sub>
</p>

**Where to get it:** there is nothing to install. Open [hub.contestkeeper.com](https://hub.contestkeeper.com) in a browser
and sign in. Keeper OS images are downloaded from the Hub, through
[Keeper Forge](https://github.com/contest-keeper/ck-forge/releases/latest).

Work in progress. It works today:

- Sticks: signed heartbeats and events, status and warnings (such as lost or late reports, or one stick
  heard from two places), network history, and one-time enrolment codes for new sticks.
- Control: messages to and from sticks, lock or unlock the screen, shut down, take a screenshot and start or
  stop recording, on one stick or a batch, and extra allowed sites per contest or stick.
- Contests: a Codeforces or vJudge round per contest, a stick admin password for each, and matching of judge
  submissions to stick events. Whoever logged in to a judge on a stick is also checked without naming a
  contest. Watching Kilonova is not built.
- People: accounts and organizations with owner, admin and viewer roles, invitations, and mail through Azure
  Communication Services.
- Keeper Forge: sign-in through the browser, stick registration, contest profiles and signed stick settings.
  Admins edit and delete profiles on the Profiles page too; a contest's default profile is deleted only after
  a second confirmation, which takes it off that contest.
- With Azure Storage: image downloads, and recordings and screenshots uploaded by sticks.
- Optional `ck-hub ingress`: a proxy that queues what sticks send in Azure Service Bus while the Hub cannot
  take it, and shows a status page.

## How it fits

<p align="center"><img src="docs/images/how-it-fits.svg" width="100%" alt="Keeper Forge writes the USB sticks and registers them with Keeper Hub. Each stick sends signed reports to the Hub and gets commands back. Contestants submit to the judge, and the Hub reads the judge's submission list to compare."></p>

[Keeper Forge](https://github.com/contest-keeper/ck-forge) prepares the sticks,
[Keeper OS](https://github.com/contest-keeper/ck-os) runs on them,
[Keeper Hub](https://github.com/contest-keeper/ck-hub) collects what they report and compares it with
the judge. They share the code in [ck-protocol](https://github.com/contest-keeper/ck-protocol); the Hub is
deployed with [ck-infra](https://github.com/contest-keeper/ck-infra).

## Allowed sites during a contest

<p align="center"><img src="docs/images/hub-allowed-sites.svg" width="100%" alt="The organizer allows a site in Keeper Hub. The stick's next heartbeat carries a hash of its list, the Hub answers with a signed command holding the new list, the stick reloads its proxy and saves the list, then reports the result."></p>

A stick gets the contest's list and its own list together. An image too old to report its list cannot be
sent one.

## Run

```sh
cargo run -p ck-hub -- --registry ck-registry.json --log hub.log
```

Open `http://127.0.0.1:8088`. The Hub needs a database: pass `--cosmos-endpoint` (or `CK_COSMOS_ENDPOINT`) and
`--cosmos-region`, or it refuses to start. No account exists in a new database, so nobody can sign in until you add one:
[accounts](docs/accounts.md).
`--registry` is the file `ck-forge` writes; it holds every stick's secret, so keep it private.
`cargo run -p ck-hub -- --help` lists every flag; the main ones are explained in
[docs/configuration.md](docs/configuration.md).

## Deploy and first use

[ck-infra](https://github.com/contest-keeper/ck-infra) deploys it to Azure; every release also publishes the
image `ghcr.io/contest-keeper/ck-hub`. Then:

1. Make the first account and an organization from the command line ([docs/accounts.md](docs/accounts.md)).
2. Register the sticks, from Keeper Forge or with `ck-hub import-registry`.
3. Sign in on the page and add the contest.

With the optional proxy (`ck-hub ingress`), what sticks send is kept while the Hub cannot take it:

<p align="center"><img src="docs/images/hub-outage-queue.svg" width="100%" alt="Sticks report to the proxy, which passes reports on to Keeper Hub. While the Hub cannot take them, the proxy puts them in an Azure Service Bus queue, and the Hub reads them later."></p>

The proxy also serves a public status page at `/status`.

## Security and privacy

- Contact for privacy, security, legal matters and abuse: [support@contestkeeper.com](mailto:support@contestkeeper.com).
- Passwords are stored only as Argon2id hashes, session tokens only as hashes. Run the Hub behind HTTPS.
- Sticks sign what they send with their own secret. The database and the `--registry` file hold those
  secrets: keep both private.
- Every member of an organization, viewers included, can see its sticks' reports and recordings.
- Uploaded recordings are deleted after 30 days unless `CK_RECORDING_RETENTION_DAYS` says otherwise. A
  stick's reports have no time limit; archiving a stick deletes it and its data after 7 or 30 days.
  Submissions read from the judge are not deleted with a stick.
- What a stick records and sends is listed in [ck-os](https://github.com/contest-keeper/ck-os/blob/develop/README.md#security-and-privacy).

## Troubleshooting

| Problem | Check |
|---|---|
| Nobody can sign in | Without a Cosmos DB address there are no accounts ([docs/accounts.md](docs/accounts.md)). |
| Sign-up or password reset answers `503` | Mail is not set up (`--mail`, [docs/configuration.md](docs/configuration.md)). |
| Login answers `429` | Too many wrong passwords from this network address; wait 5 minutes. |
| A stick's reports are refused (`401`) | The Hub does not know the stick, or its secret differs. Register it. |
| Keeper Forge cannot get settings signed | The Hub has no `CK_CONFIG_SIGNING_KEY`. |

## Known limits

- Not tested end to end with a real contest on real sticks.
- Watching Kilonova is not built.
- Run one copy only: login lockouts are counted in memory.

## Test

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Store tests also run on Cosmos DB when the emulator is set up; see [docs/configuration.md](docs/configuration.md#tests-with-cosmos-db).

## Documentation

- [docs/configuration.md](docs/configuration.md): the main flags and environment variables, and the Cosmos DB tests.
- [docs/accounts.md](docs/accounts.md): accounts, organizations, roles, staff, invitations and registering sticks.
- [docs/api.md](docs/api.md): the main HTTP routes.
- [docs/contest-flags.md](docs/contest-flags.md): what each contest flag means, and what it does not prove.
- [docs/non-relational-store.md](docs/non-relational-store.md): how the data is stored.
- [docs/two-places.md](docs/two-places.md): how the Hub spots a copied stick.
- [docs/capacity.md](docs/capacity.md) and [docs/replicas.md](docs/replicas.md): how many sticks one Hub takes, and why it runs as one copy.
- [docs/storage-identity.md](docs/storage-identity.md): how storage links are signed.
- [docs/user-checks.md](docs/user-checks.md): checks a person runs by hand on the develop Hub.

## Contributing

Read the [contribution guide](https://github.com/contest-keeper/.github/blob/main/CONTRIBUTING.md)
and [code conventions](https://github.com/contest-keeper/.github/tree/main/conventions)
before submitting changes. Report vulnerabilities using the
[security policy](https://github.com/contest-keeper/.github/blob/main/SECURITY.md).

## License

[Apache License 2.0](LICENSE).
