//! Acceptances of the terms and DPA, in the partition of their organization. Id `terms:<entry id>`.
//! Never deleted by the retention job.

use serde::{Deserialize, Serialize};

use super::commands::ord;
use super::{CosmosStore, failed, micros};
use crate::store::StoreError;
use crate::terms::TermsAcceptance;

#[derive(Serialize, Deserialize)]
struct TermsDoc {
    id: String,
    pk: String,
    kind: String,
    ord: String,
    entry: TermsAcceptance,
}

impl CosmosStore {
    pub(super) fn x_add_terms_acceptance(
        &self,
        organization: &str,
        entry: &TermsAcceptance,
    ) -> Result<(), StoreError> {
        let doc = TermsDoc {
            id: format!("terms:{}", entry.id),
            pk: organization.to_owned(),
            kind: "terms".to_owned(),
            ord: ord(micros(entry.at), &entry.id),
            entry: entry.clone(),
        };
        if self.create_doc(organization, &doc.id, &doc)? {
            Ok(())
        } else {
            Err(failed("an acceptance with this id exists"))
        }
    }

    pub(super) fn x_terms_acceptances(
        &self,
        organization: &str,
    ) -> Result<Vec<TermsAcceptance>, StoreError> {
        Ok(self
            .query_docs::<TermsDoc>(
                organization,
                "SELECT * FROM c WHERE c.pk = @pk AND c.kind = 'terms' ORDER BY c.ord DESC",
                &[("@pk", organization.into())],
            )?
            .into_iter()
            .map(|doc| doc.entry)
            .collect())
    }
}
