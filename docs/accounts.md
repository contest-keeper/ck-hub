# Accounts, organizations and sticks

**In short:** people sign in to the Hub with an email and a password, and belong to one or more
organizations as `owner`, `admin` or `viewer`. A new Hub has no accounts: make the first one from the
command line, then invite everyone else from the **People** page. Sticks never use accounts; each one signs
what it sends with its own secret.

## Accounts and organizations

People belong to organizations. The page and the stick list show one organization at a time.
Accounts need a database (Cosmos DB). Staff make them from the command line:

```sh
ck-hub create-user ana@example.org --cosmos-endpoint https://NAME.documents.azure.com:443/ --cosmos-region "West Europe"
ck-hub create-org rcpc --name "RCPC" --owner ana@example.org --cosmos-endpoint https://NAME.documents.azure.com:443/ --cosmos-region "West Europe"
ck-hub add-member rcpc bo@example.org --role viewer --cosmos-endpoint https://NAME.documents.azure.com:443/ --cosmos-region "West Europe"
```

The password (at least 12 characters) is asked for at a prompt without echo, twice. It is never taken
from an argument or the environment, so it is not left in a shell history or a process list. The
roles are `owner`, `admin` and `viewer`; an owner may do everything an admin may. Only an Argon2id
hash of the password is stored, and only a hash of each session token, so a copy of the database
cannot be used to log in.

Everything a stick reports belongs to one organization. The store keeps organizations apart by the
partition: everything of one organization lives in the partition named by its id, and every query of
organization data is run in that partition. Cosmos DB has no row-level security to fall back on, so the
shared store tests check this explicitly.

Platform staff are accounts with a flag, set from the command line:

```sh
ck-hub make-staff ana@example.org --cosmos-endpoint https://NAME.documents.azure.com:443/ --cosmos-region "West Europe"
ck-hub revoke-staff ana@example.org --cosmos-endpoint https://NAME.documents.azure.com:443/ --cosmos-region "West Europe"
```

A staff account sees a Platform panel on the page where it makes an organization and invites its
first owner by mail.

Owners and admins invite people from the **People** page (or the [invitation routes](api.md)).
The invited person opens the link, logs in or signs up with the address the invitation was sent to,
and joins with the invited role. The link carries its token after the `#`, works once, ends after 7
days and is kept only as a hash. Invitation mail counts against the same mail limits as other mail.

Anyone can sign up on the page when the Hub can send mail, but an account has no access until an
owner invites it or staff add it to an organization (`ck-hub add-member`); the page says so. Links in the mail
carry their token after the `#`, so it never reaches a server log and a mail scanner that opens the
link does not use it up. A link works once. At most 3 mails go to one address in 5 minutes and 120
in a minute from the whole Hub; over that, nothing is sent and the answer stays the same. Accounts
nobody confirmed are removed after 48 hours. Accounts made from the command line, and every account
that existed before sign-up, count as confirmed.

The cookie is `Secure`, so run the Hub behind HTTPS (the browser also accepts it on `localhost`).
Sticks do not use accounts: their heartbeats and events are signed with their own secret.
A Hub started without a database has no accounts, so nobody can look at it.

## Registering sticks

A stick is known to the Hub when its id and secret are in the database or in the `--registry` file
(or both). The normal way is that the admin tool sends its registry over HTTPS with an admin
account (`ck-forge registry push`, or the Hub page of the window; both use `POST /api/v1/orgs/{slug}/sticks`).
The fallback, for an admin with no connection, is to bring the registry file to the Hub:

```sh
ck-hub import-registry ck-registry.json --org rcpc --cosmos-endpoint https://NAME.documents.azure.com:443/ --cosmos-region "West Europe"
```

or to send the file to the same endpoint as an admin. Both are safe to repeat.

The database holds each stick's secret, because the Hub checks the signatures with it. Treat the
database like the registry file: private, backed up, and not shared. Replacing the
secrets with public keys, so the Hub holds nothing that can sign for a stick, is planned but not built.
