//! The privacy notice of an organization (W7 7.4): the text the stick shows on its login screen. The
//! Hub keeps one saved text per organization and offers draft defaults in English and Romanian.
//! Forge writes only a saved text into the stick settings, never a default.
//!
//! The defaults are drafts: the organization's data protection contact must approve them before a
//! release, and the Romanian text has had no native-speaker review.

use crate::hub::Hub;
use crate::store::StoreError;

/// The same limit as `Settings::privacy_notice` in ck-protocol, which refuses anything else when
/// Forge signs the settings.
pub const MAX_CHARS: usize = 2000;

pub const DEFAULT_EN: &str = "This computer records your screen and what you submit while the contest runs. \
The recordings and the list of sites you open are kept by the organisers to check the contest results \
and to settle disputes. They are deleted after the retention period set by the organisers. \
Do not enter personal data that the contest does not need.\n\
Ask the organisers who keeps your data, for how long, and how to ask for access or deletion.";

pub const DEFAULT_RO: &str = "Acest calculator înregistrează ecranul și ceea ce trimiți cât timp se desfășoară concursul. \
Înregistrările și lista site-urilor deschise sunt păstrate de organizatori pentru verificarea rezultatelor \
și pentru rezolvarea contestațiilor. Ele sunt șterse după perioada de păstrare stabilită de organizatori. \
Nu introduce date personale de care concursul nu are nevoie.\n\
Întreabă organizatorii cine îți păstrează datele, cât timp și cum poți cere accesul sau ștergerea lor.";

#[derive(Debug)]
pub enum PrivacyError {
    /// The text is not allowed. Nothing was kept.
    Invalid(String),
    Store(StoreError),
}

impl From<StoreError> for PrivacyError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// 1 to [`MAX_CHARS`] characters, line breaks allowed, no other control or text-direction
/// character. Copied from `is_valid_privacy_notice` in ck-protocol (not public there).
#[must_use]
pub fn is_valid_notice(text: &str) -> bool {
    (1..=MAX_CHARS).contains(&text.chars().count())
        && !text.chars().any(|c| {
            (c.is_control() && c != '\n')
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

impl Hub {
    /// Saves the notice, or goes back to the defaults with `None`.
    ///
    /// # Errors
    /// [`PrivacyError::Invalid`] when the text is empty, too long or holds control characters.
    pub fn set_privacy_notice(
        &self,
        organization: &str,
        text: Option<&str>,
    ) -> Result<(), PrivacyError> {
        if text.is_some_and(|t| !is_valid_notice(t)) {
            return Err(PrivacyError::Invalid(format!(
                "the notice is 1 to {MAX_CHARS} characters, with no control characters besides line breaks"
            )));
        }
        self.store.put_privacy_notice(organization, text)?;
        Ok(())
    }

    /// The saved notice, if the organization wrote one.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    pub fn privacy_notice_of(&self, organization: &str) -> Result<Option<String>, StoreError> {
        self.store.privacy_notice(organization)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_allowed_text() {
        assert!(is_valid_notice(DEFAULT_EN) && is_valid_notice(DEFAULT_RO));
    }
}
