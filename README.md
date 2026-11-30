<p align="center">
  <img src="docs/brand/logo.svg" width="96" height="96" alt="Keeper Hub logo">
</p>

# ck-hub

Keeper Hub is the Contest Keeper server. Sticks report to it, organizers watch their contest on it, and
it follows the judge (Codeforces, vJudge) to flag submissions that did not come from a contest machine.

<p align="center">
  <img src="docs/images/hub-sticks.jpg" width="100%" alt="The Keeper Hub page: five sticks with their status, the person logged in and the last time each was seen">
  <br>
  <sub>The page organizers watch. Demo data: the page served with a made-up answer, not a live Hub.</sub>
</p>

Work in progress. It works today: signed heartbeats and events from sticks, accounts and organizations with
owner, admin and viewer roles, invitations, mail through Azure Communication Services, and matching of judge
submissions to stick events for Codeforces and vJudge. Watching Kilonova is not built.

## Run

```sh
cargo run -p ck-hub -- --registry ck-registry.json --log hub.log
```

Open `http://127.0.0.1:8088`. Without `--cosmos-endpoint` the data is kept in memory and lost when the Hub
stops; accounts need a database. `--registry` is the file `ck-forge` writes; it holds every stick's secret, so
keep it private. All flags are in [docs/configuration.md](docs/configuration.md).

To deploy it, see [ck-infra](https://github.com/contest-keeper/ck-infra) (Azure or Docker Compose).

## Test

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Store tests also run on Cosmos DB when the emulator is set up; see [docs/configuration.md](docs/configuration.md#tests-with-cosmos-db).

## Documentation

- [docs/configuration.md](docs/configuration.md): every flag and environment variable, and the Cosmos DB tests.
- [docs/accounts.md](docs/accounts.md): accounts, organizations, roles, staff, invitations and registering sticks.
- [docs/api.md](docs/api.md): every HTTP route.
- [docs/non-relational-store.md](docs/non-relational-store.md): how the data is laid out.

## Contributing

Read the [contribution guide](https://github.com/contest-keeper/.github/blob/main/CONTRIBUTING.md)
and [code conventions](https://github.com/contest-keeper/.github/tree/main/conventions)
before submitting changes. Report vulnerabilities using the
[security policy](https://github.com/contest-keeper/.github/blob/main/SECURITY.md).

## License

[Apache License 2.0](LICENSE).
