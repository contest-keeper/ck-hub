//! The few document operations every group of the Cosmos DB store is built from.

use std::fmt::Write;

use azure_core::http::Etag;
use azure_data_cosmos::options::{ItemWriteOptions, Precondition};
use azure_data_cosmos::{FeedScope, Query};
use futures::TryStreamExt;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::{ATTEMPTS, CosmosStore, StoreError, failed};

/// The partition of everything that is not inside one organization: accounts, sessions, mailed
/// tokens, organizations and who belongs to them, invitations, the list of sticks and the
/// enrolment codes. A batch can change several of these documents at once only because they
/// share a partition, which is what keeps "one email, one account" and "one stick id, one
/// organization" true when two writers meet.
pub(super) const GLOBAL: &str = "_g";

/// A new random id, as 32 hex digits.
pub(super) fn new_id() -> String {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).expect("the system has random bytes");
    bytes.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

impl CosmosStore {
    /// Keeps a new document. `false` when the id is taken, so the id is the uniqueness rule.
    pub(super) fn create_doc<T: Serialize>(
        &self,
        pk: &str,
        id: &str,
        doc: &T,
    ) -> Result<bool, StoreError> {
        match self
            .runtime
            .block_on(self.container.create_item(pk.to_owned(), id, doc, None))
        {
            Ok(_) => Ok(true),
            Err(error) if error.status().is_conflict() => Ok(false),
            Err(error) => Err(self.failed_operation(error)),
        }
    }

    pub(super) fn upsert_doc<T: Serialize>(
        &self,
        pk: &str,
        id: &str,
        doc: &T,
    ) -> Result<(), StoreError> {
        self.run(self.container.upsert_item(pk.to_owned(), id, doc, None))
            .map(|_| ())
    }

    /// Replaces a document only if nobody changed it since `etag`. `false` means somebody did.
    pub(super) fn replace_doc<T: Serialize>(
        &self,
        pk: &str,
        id: &str,
        doc: &T,
        etag: Etag,
    ) -> Result<bool, StoreError> {
        let options = ItemWriteOptions::default().with_precondition(Precondition::if_match(etag));
        match self.runtime.block_on(self.container.replace_item(
            pk.to_owned(),
            id,
            doc,
            Some(options),
        )) {
            Ok(_) => Ok(true),
            Err(error)
                if error.status().is_precondition_failed() || error.status().is_not_found() =>
            {
                Ok(false)
            }
            Err(error) => Err(self.failed_operation(error)),
        }
    }

    /// `false` when there was no such document.
    pub(super) fn delete_doc(&self, pk: &str, id: &str) -> Result<bool, StoreError> {
        match self
            .runtime
            .block_on(self.container.delete_item(pk.to_owned(), id, None))
        {
            Ok(_) => Ok(true),
            Err(error) if error.status().is_not_found() => Ok(false),
            Err(error) => Err(self.failed_operation(error)),
        }
    }

    /// The documents of one partition that a query selects. `params` are the `@name` values.
    pub(super) fn query_docs<T: DeserializeOwned + Send + 'static>(
        &self,
        pk: &str,
        text: &str,
        params: &[(&str, serde_json::Value)],
    ) -> Result<Vec<T>, StoreError> {
        let mut query = Query::from(text);
        for (name, value) in params {
            query = query.with_parameter(*name, value).map_err(failed)?;
        }
        self.runtime.block_on(async {
            let mut pages = self
                .container
                .query_items::<T>(query, FeedScope::partition(pk.to_owned()), None)
                .await
                .map_err(|error| self.failed_operation(error))?;
            let mut found = Vec::new();
            while let Some(doc) = pages
                .try_next()
                .await
                .map_err(|error| self.failed_operation(error))?
            {
                found.push(doc);
            }
            Ok(found)
        })
    }

    /// Changes one document with `change`, retrying when another writer got there first.
    /// `None` when there is no such document.
    pub(super) fn update_doc<T, R>(
        &self,
        pk: &str,
        id: &str,
        mut change: impl FnMut(&mut T) -> R,
    ) -> Result<Option<R>, StoreError>
    where
        T: Serialize + DeserializeOwned,
    {
        for _ in 0..ATTEMPTS {
            let Some((mut doc, etag)) = self.read::<T>(pk, id)? else {
                return Ok(None);
            };
            let result = change(&mut doc);
            if self.replace_doc(pk, id, &doc, etag)? {
                return Ok(Some(result));
            }
        }
        Err(failed(
            "a document could not be changed: too many writers at once",
        ))
    }
}
