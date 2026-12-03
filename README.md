<p align="center">
  <img src="docs/brand/logo.svg" width="96" height="96" alt="Keeper Hub logo">
</p>

<h1 align="center">Keeper Hub</h1>

Keeper Hub is the Contest Keeper server. Sticks report to it, organizers watch their contest on it, and
it follows the judge (Codeforces, vJudge) to flag submissions that did not come from a contest machine.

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
  <a href="docs/api.md">API</a> &middot;
  <a href="https://github.com/contest-keeper/ck-infra">Deploy</a> &middot;
  <a href="https://github.com/contest-keeper">Contest Keeper</a>
</p>

<p align="center">
  <img src="docs/images/hub-sticks.jpg" width="100%" alt="The Sticks page of Keeper Hub: five sticks, four online and one offline, each with its team, room, last seen time and submission count">
  <br>
  <sub>The page organizers watch, from a Hub run locally on the memory store, with an account and sticks added for the picture. All data is made up.</sub>
</p>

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
- With Azure Storage: image downloads, and recordings and screenshots uploaded by sticks.
- Optional `ck-hub ingress`: a proxy that queues what sticks send in Azure Service Bus while the Hub cannot
  take it, and shows a status page.

## Run

```sh
cargo run -p ck-hub -- --registry ck-registry.json --log hub.log
```

Open `http://127.0.0.1:8088`. Without `--cosmos-endpoint` (or `CK_COSMOS_ENDPOINT`) the data is kept in memory and lost when the Hub
stops, and no account exists, so nobody can sign in: [accounts](docs/accounts.md) need a database.
`--registry` is the file `ck-forge` writes; it holds every stick's secret, so keep it private.
`cargo run -p ck-hub -- --help` lists every flag; the main ones are explained in
[docs/configuration.md](docs/configuration.md).

To deploy it, see [ck-infra](https://github.com/contest-keeper/ck-infra) (Azure).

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
- [docs/non-relational-store.md](docs/non-relational-store.md): how the data is laid out.

## Contributing

Read the [contribution guide](https://github.com/contest-keeper/.github/blob/main/CONTRIBUTING.md)
and [code conventions](https://github.com/contest-keeper/.github/tree/main/conventions)
before submitting changes. Report vulnerabilities using the
[security policy](https://github.com/contest-keeper/.github/blob/main/SECURITY.md).

## License

[Apache License 2.0](LICENSE).
