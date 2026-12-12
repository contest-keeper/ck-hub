//! Organization recording keys and age-encrypted media.

use std::io::{BufReader, Cursor, Read};

use age::secrecy::{ExposeSecret, SecretString};
use age::x25519::Identity;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

use crate::Hub;
use crate::key_vault::{KeyWrapping, WrappedKey};
use crate::store::{Organization, Store, StoreError};

const AGE_MAGIC: &[u8] = b"age-encryption.org/v1\n";
// A single age X25519 stanza is short. Bound parsing even for a malformed multi-gigabyte file.
const MAX_AGE_HEADER_BYTES: usize = 8 * 1024;

/// The public recipient and the wrapped private identity kept with one organization.
#[derive(Clone, Serialize, Deserialize)]
pub struct OrganizationDataKey {
    recipient: String,
    private_key: WrappedKey,
}

impl OrganizationDataKey {
    #[allow(deprecated)] // Signed settings require the classic age X25519 recipient.
    fn generate(wrapping: &KeyWrapping) -> Result<Self, StoreError> {
        let identity = Identity::generate();
        let recipient = identity.to_public().to_string();
        let secret = identity.to_string();
        let encoded = SecretString::from(URL_SAFE_NO_PAD.encode(secret.expose_secret().as_bytes()));
        let private_key = wrapping
            .wrap(&key_scope(&recipient), encoded.expose_secret())
            .map_err(|_| StoreError("the organization data key could not be wrapped".to_owned()))?;
        Ok(Self {
            recipient,
            private_key,
        })
    }

    fn identity(&self, wrapping: &KeyWrapping) -> Result<Identity, StoreError> {
        let failed = || StoreError("the organization data key could not be opened".to_owned());
        let encoded = SecretString::from(
            wrapping
                .unwrap(&key_scope(&self.recipient), &self.private_key)
                .map_err(|_| failed())?,
        );
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded.expose_secret())
            .map_err(|_| failed())?;
        let secret = SecretString::from(String::from_utf8(bytes).map_err(|_| failed())?);
        let identity: Identity = secret.expose_secret().parse().map_err(|_| failed())?;
        // A stored recipient and an unrelated wrapped identity must never be treated as a pair.
        if identity.to_public().to_string() != self.recipient {
            return Err(failed());
        }
        Ok(identity)
    }
}

fn key_scope(recipient: &str) -> String {
    format!("ck-org-data-key-v1/{recipient}")
}

impl Hub {
    pub(crate) fn insert_organization(
        &self,
        slug: &str,
        name: &str,
    ) -> Result<Option<Organization>, StoreError> {
        let key = self
            .sessions
            .key_wrapping
            .as_deref()
            .map(OrganizationDataKey::generate)
            .transpose()?;
        self.store
            .create_organization_with_data_key(slug, name, key.as_ref())
    }

    pub(crate) fn organization_data_recipient(
        &self,
        organization: &str,
    ) -> Result<Option<String>, StoreError> {
        let Some(wrapping) = self.sessions.key_wrapping.as_deref() else {
            return Ok(None);
        };
        let key = if let Some(key) = self.store.organization_data_key(organization)? {
            key
        } else {
            // Old organizations acquire a key the first time Forge asks. Concurrent requests
            // receive the same persisted recipient before any settings can name it.
            let new = OrganizationDataKey::generate(wrapping)?;
            self.store
                .set_organization_data_key_if_missing(organization, &new)?
        };
        Ok(Some(key.recipient))
    }
}

pub(crate) fn organization_identity(
    store: &dyn Store,
    wrapping: Option<&KeyWrapping>,
    organization: &str,
) -> Result<Identity, StoreError> {
    let missing = || StoreError("the organization data key is unavailable".to_owned());
    let wrapping = wrapping.ok_or_else(missing)?;
    store
        .organization_data_key(organization)?
        .ok_or_else(missing)?
        .identity(wrapping)
}

pub(crate) fn valid_age_media_header(bytes: &[u8]) -> bool {
    bytes.starts_with(AGE_MAGIC)
        && age::Decryptor::new_buffered(&bytes[..bytes.len().min(MAX_AGE_HEADER_BYTES)])
            .is_ok_and(|decryptor| !decryptor.is_scrypt())
}

pub(crate) fn read_media(
    mut reader: Box<dyn Read + Send>,
    identity: impl FnOnce() -> Result<Identity, StoreError>,
) -> Result<Box<dyn Read + Send>, StoreError> {
    let failed = || StoreError("the encrypted media could not be opened".to_owned());
    let mut prefix = Vec::new();
    reader
        .by_ref()
        .take(AGE_MAGIC.len() as u64)
        .read_to_end(&mut prefix)
        .map_err(|_| failed())?;
    if prefix != AGE_MAGIC {
        return Ok(Box::new(Cursor::new(prefix).chain(reader)));
    }
    reader
        .by_ref()
        .take((MAX_AGE_HEADER_BYTES - AGE_MAGIC.len()) as u64)
        .read_to_end(&mut prefix)
        .map_err(|_| failed())?;
    if !valid_age_media_header(&prefix) {
        return Err(failed());
    }
    let input = BufReader::new(Cursor::new(prefix).chain(reader));
    let decryptor = age::Decryptor::new_buffered(input).map_err(|_| failed())?;
    let identity = identity()?;
    let decrypted = decryptor
        .decrypt(std::iter::once(&identity as &dyn age::Identity))
        .map_err(|_| failed())?;
    Ok(Box::new(decrypted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(deprecated)] // The settings contract uses the classic age X25519 recipient.
    fn age_media_is_readable_only_with_its_identity() {
        let identity = Identity::generate();
        let other = Identity::generate();
        let plaintext = b"recorded pixels".repeat(8_000);
        let ciphertext = age::encrypt(&identity.to_public(), &plaintext).expect("encrypt");
        assert!(
            !ciphertext
                .windows(15)
                .any(|part| part == b"recorded pixels")
        );
        let open = |key| read_media(Box::new(Cursor::new(ciphertext.clone())), || Ok(key));
        assert!(open(other).is_err());
        let mut reader = open(identity).expect("decrypt");
        let mut clear = Vec::new();
        reader.read_to_end(&mut clear).expect("read all chunks");
        assert_eq!(clear, plaintext);
    }

    #[cfg(feature = "cosmos-emulator")]
    #[test]
    fn the_saved_organization_key_holds_only_a_wrapped_identity() {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).expect("test KEK");
        let kek = base64::engine::general_purpose::STANDARD.encode(bytes);
        let wrapping = KeyWrapping::Emulator(Box::new(
            crate::SecretBox::from_base64(&kek).expect("emulator KEK"),
        ));
        let key = OrganizationDataKey::generate(&wrapping).expect("wrapped organization key");
        let identity = key.identity(&wrapping).expect("unwrap");
        let private = identity.to_string();
        let saved = serde_json::to_string(&key).expect("serialize organization key");
        assert!(!saved.contains(private.expose_secret()));
        assert!(!saved.contains(&URL_SAFE_NO_PAD.encode(private.expose_secret().as_bytes())));
        let mut restored: OrganizationDataKey =
            serde_json::from_str(&saved).expect("read saved key");
        assert_eq!(
            restored
                .identity(&wrapping)
                .expect("unwrap saved key")
                .to_public()
                .to_string(),
            key.recipient
        );
        restored.recipient = OrganizationDataKey::generate(&wrapping)
            .expect("another key")
            .recipient;
        assert!(restored.identity(&wrapping).is_err());
    }

    #[test]
    fn a_malformed_age_header_is_refused_before_a_key_is_read() {
        let mut ciphertext = AGE_MAGIC.to_vec();
        ciphertext.extend(std::iter::repeat_n(b'-', MAX_AGE_HEADER_BYTES));
        let reader = read_media(Box::new(Cursor::new(ciphertext)), || {
            panic!("a malformed file needs no key")
        });
        assert!(reader.is_err());
    }

    #[test]
    fn legacy_media_does_not_fetch_a_key() {
        let bytes = b"old recording";
        let mut reader = read_media(Box::new(Cursor::new(bytes)), || {
            panic!("legacy media needs no key")
        })
        .expect("open legacy media");
        let mut clear = Vec::new();
        reader.read_to_end(&mut clear).expect("read");
        assert_eq!(clear, bytes);
    }
}
