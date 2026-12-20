# Signing storage links with the Hub's managed identity

**In short:** download and upload links to Azure Storage are signed with a short-lived key the Hub gets for its
own Azure identity, so no storage account key has to be stored anywhere.

With `CK_DOWNLOAD_ACCOUNT` set and no `CK_DOWNLOAD_KEY`, the Hub signs links with a **user delegation key** of
its managed identity. This is how ck-infra deploys it. `CK_DOWNLOAD_KEY` (the storage account key) still works,
for a Hub outside Azure.

How it works (`crates/ck-hub/src/delegation.rs`): Azure Container Apps gives the app
`IDENTITY_ENDPOINT` and `IDENTITY_HEADER`. The Hub trades them for a token for
`https://storage.azure.com/` (the `AZURE_CLIENT_ID` variable names a user-assigned identity), asks the
blob service for a user delegation key valid for six hours, and signs links with it. A thread asks
again every hour; a link never outlives the key. While there is no key, the routes that need a link
answer `503` and recordings fail, and the log says why (never the token or the key).

The identity needs (ck-infra makes them): `Storage Blob Delegator` on the account, `Storage Blob Data
Reader` on the downloads container and `Storage Blob Data Contributor` on the recordings container.

## Self-test at start

At start the Hub reads a blob that does not exist in each container with a freshly signed link. The storage service checks the signature before it looks for the blob, so `404` means the signature and role are good and `403` means they are not. The log says `storage self-test: <container> accepts the links (404)` or `storage self-test failed: ... refuses the links: 403, <error code>`. Nothing is written and the link is never logged. It does not cover Put Block or delete, so check one recording upload by hand.

## If links are refused

A link that answers `403` with `AuthorizationPermissionMismatch` or `AuthenticationFailed` means the signature or a
role is wrong. Check the three roles above, and the start-up log line of the self-test. To roll back, set
`CK_DOWNLOAD_KEY` again.
