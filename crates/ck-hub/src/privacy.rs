//! The privacy notice of an organization (W7 7.4): the text the stick shows on its login screen. The
//! Hub keeps one saved text per organization and offers draft defaults in English and Romanian.
//! Forge writes only a saved text into the stick settings, never a default.
//!
//! The defaults are the texts the owner approved on 2026-12-10 (legal pack, section 05). They hold
//! `[...]` placeholders the organisation must fill in: a contest is not saved while the saved notice
//! still has one.

use crate::hub::Hub;
use crate::store::StoreError;

/// The same limit as `Settings::privacy_notice` in ck-protocol, which refuses anything else when
/// Forge signs the settings.
pub const MAX_CHARS: usize = 2000;

pub const DEFAULT_EN: &str = r"Privacy Notice — Contest Monitoring

Controller: [Organiser legal name, address, contact email].

What is recorded: During this supervised contest, Keeper OS records your screen, web traffic routed through the contest proxy (visited sites and HTTP/HTTPS requests to allowed contest platforms), judge submissions, and deterministic technical integrity signals (hardware, USB, window, and network changes). Do not enter personal passwords or unrelated personal data.

Purpose & basis: Ensuring fair competition and resolving disputes, based on [contest rules (Art. 6(1)(b) GDPR) and legitimate interest (Art. 6(1)(f)) / public interest task (Art. 6(1)(e))], plus prior written consent for proxy/HTTPS monitoring. Technical flags alert the jury only; no automated decisions are made—a human jury decides everything.

Access & hosting: Authorised organiser/jury staff and—strictly upon organiser support request or security incident, under confidentiality and access logging—authorised technical staff of Contest Keeper (processor: Robert-Andrei Popa, Strada Ion Tuculescu, Craiova, Dolj, 200746, Romania; support@contestkeeper.com). Hosted in the EU (Microsoft Azure, Sweden Central).

Retention: Deleted automatically [30/60/90] days after final results (held longer only for active disputes). Isolated backups expire permanently within 7 days (database) and 14 days (recordings).

Your rights: Contact the organiser above for access (including a data copy), correction, deletion, restriction, or objection. You may also complain to ANSPDCP (dataprotection.ro) or your local authority.";

pub const DEFAULT_RO: &str = r"Notă de informare — Monitorizarea concursului

Operator de date: [Denumirea legală a organizatorului, adresa, email de contact].

Ce se înregistrează: Pe durata acestui concurs supravegheat, Keeper OS înregistrează ecranul, traficul web prin proxy-ul de concurs (site-urile accesate și cererile HTTP/HTTPS către platformele permise), submisiile trimise și semnale tehnice deterministe de integritate (modificări hardware, USB, ferestre și rețea). Nu introduceți parole personale sau date fără legătură cu concursul.

Scop și temei: Asigurarea corectitudinii concursului și soluționarea contestațiilor, în temeiul [regulamentului (art. 6(1)(b) RGPD) și interesului legitim (art. 6(1)(f)) / sarcinii de interes public (art. 6(1)(e))] și al consimțământului prealabil scris pentru monitorizarea proxy/HTTPS. Semnalările sunt doar orientative; nu există decizii automate — juriul uman decide totul.

Acces și găzduire: Personalul autorizat al organizatorului/juriului și — strict la cererea de suport a organizatorului sau în caz de incident de securitate, sub confidențialitate și jurnalizare — personalul tehnic autorizat al Contest Keeper (persoană împuternicită: Robert-Andrei Popa, Strada Ion Tuculescu, Craiova, Dolj, 200746, România; support@contestkeeper.com). Găzduire în UE (Microsoft Azure, Sweden Central).

Păstrare: Ștergere automată la [30/60/90] zile de la rezultatele finale (prelungită doar pentru contestații active). Copiile izolate de siguranță expiră definitiv în 7 zile (baza de date) și 14 zile (înregistrări).

Drepturile tale: Contactează organizatorul pentru acces (inclusiv o copie a datelor), rectificare, ștergere, restricționare sau opoziție. Poți depune plângere la ANSPDCP (dataprotection.ro).";

/// The first `[...]` template placeholder of the text, brackets included. The defaults carry some
/// for the organisation to fill in (controller, legal basis, retention).
#[must_use]
pub fn placeholder_in(text: &str) -> Option<&str> {
    let start = text.find('[')?;
    let end = start + text[start..].find(']')?;
    Some(&text[start..=end])
}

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

    /// Refuses a contest while the organisation's saved notice still has a `[...]` placeholder.
    ///
    /// # Errors
    /// [`PrivacyError::Invalid`] naming the placeholder, or [`PrivacyError::Store`].
    pub fn check_notice_filled(&self, organization: &str) -> Result<(), PrivacyError> {
        if let Some(text) = self.store.privacy_notice(organization)?
            && let Some(placeholder) = placeholder_in(&text)
        {
            return Err(PrivacyError::Invalid(format!(
                "the privacy notice still has the placeholder {placeholder}: fill it in under \
                 Privacy notice before the contest starts"
            )));
        }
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

    #[test]
    fn the_defaults_have_placeholders_and_no_house_number() {
        for text in [DEFAULT_EN, DEFAULT_RO] {
            assert!(placeholder_in(text).is_some());
            assert!(!text.contains("Tuculescu nr"));
            assert!(text.contains("Strada Ion Tuculescu, Craiova, Dolj, 200746"));
        }
    }

    #[test]
    fn a_filled_notice_has_no_placeholder() {
        assert_eq!(
            placeholder_in("Controller: [Name, address]."),
            Some("[Name, address]")
        );
        assert_eq!(placeholder_in("Controller: Example School."), None);
        assert_eq!(placeholder_in("a [ never closed"), None);
    }
}
