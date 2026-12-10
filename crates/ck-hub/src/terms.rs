//! The organiser's acceptance of the Terms of Service and the DPA. Entries are only added and
//! listed; they belong to the organization and are not touched by the contest-data retention job
//! (the records of processing keep them for the account's life plus three years).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::commands::new_command_id;
use crate::hub::Hub;
use crate::store::StoreError;

/// The version of the published Organiser Terms of Service and of the DPA (one document).
/// Raise it when the text changes, so an older acceptance stays what it was.
pub const TERMS_VERSION: &str = "0.2";
pub const DPA_VERSION: &str = "0.2";
/// The languages the terms are published in.
pub const TERMS_LANGUAGES: [&str; 2] = ["en", "ro"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermsAcceptance {
    pub id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub user_id: String,
    /// The address of the person when they accepted.
    pub email: String,
    pub tos_version: String,
    pub dpa_version: String,
    pub language: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TermsError {
    /// The versions are not the current ones, or the language is not one the terms exist in.
    Invalid,
    Store(String),
}

impl Hub {
    /// Records that this person accepted the current terms and DPA for the organization.
    ///
    /// # Errors
    /// [`TermsError::Invalid`] when `tos_version` or `dpa_version` is not the current one, or
    /// `language` is unknown.
    pub fn accept_terms(
        &self,
        organization: &str,
        user_id: &str,
        email: &str,
        tos_version: &str,
        dpa_version: &str,
        language: &str,
    ) -> Result<TermsAcceptance, TermsError> {
        // Only the published versions can be accepted: a stale or invented version would record consent to text nobody saw.
        if tos_version != TERMS_VERSION
            || dpa_version != DPA_VERSION
            || !TERMS_LANGUAGES.contains(&language)
        {
            return Err(TermsError::Invalid);
        }
        let entry = TermsAcceptance {
            id: new_command_id(),
            at: (self.clock)(),
            user_id: user_id.to_owned(),
            email: email.to_owned(),
            tos_version: tos_version.to_owned(),
            dpa_version: dpa_version.to_owned(),
            language: language.to_owned(),
        };
        self.store
            .add_terms_acceptance(organization, &entry)
            .map_err(|e| TermsError::Store(e.to_string()))?;
        Ok(entry)
    }

    /// Every acceptance of the organization, newest first.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    pub fn terms_acceptances(
        &self,
        organization: &str,
    ) -> Result<Vec<TermsAcceptance>, StoreError> {
        self.store.terms_acceptances(organization)
    }
}
