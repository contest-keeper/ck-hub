//! Wraps data-encryption keys using the Hub's managed identity.

use std::time::Duration as StdDuration;

use serde::{Deserialize, Serialize};

use crate::hub::Rejection;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WrappedKey {
    pub(crate) kid: String,
    pub(crate) value: String,
}

pub(crate) struct KeyVault {
    key_url: String,
    identity: String,
    identity_header: String,
    client_id: Option<String>,
    http: ureq::Agent,
}

impl KeyVault {
    pub(crate) fn new(url: &str, client_id: Option<String>) -> Result<Self, String> {
        let url = url.trim_end_matches('/');
        let host = url
            .strip_prefix("https://")
            .and_then(|url| url.strip_suffix(".vault.azure.net/keys/org-data-kek"))
            .filter(|host| {
                !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            });
        if host.is_none() {
            return Err(
                "CK_ORG_DATA_KEK_URL must name the org-data-kek Azure Key Vault key".to_owned(),
            );
        }
        let missing =
            |_| "the managed identity endpoint is required to wrap stick secrets".to_owned();
        Ok(Self {
            key_url: url.to_owned(),
            identity: std::env::var("IDENTITY_ENDPOINT").map_err(missing)?,
            identity_header: std::env::var("IDENTITY_HEADER").map_err(missing)?,
            client_id,
            http: ureq::Agent::config_builder()
                .timeout_global(Some(StdDuration::from_secs(8)))
                .max_redirects(0)
                .build()
                .into(),
        })
    }

    pub(crate) fn wrap(&self, value: &str) -> Result<WrappedKey, Rejection> {
        self.call(&self.key_url, "wrapkey", value)
    }

    pub(crate) fn unwrap(&self, envelope: &WrappedKey) -> Result<String, Rejection> {
        if !self.key_version(&envelope.kid) {
            return Err(Rejection::Unavailable);
        }
        Ok(self
            .call(&envelope.kid, "unwrapkey", &envelope.value)?
            .value)
    }

    fn key_version(&self, kid: &str) -> bool {
        kid.strip_prefix(&self.key_url)
            .and_then(|suffix| suffix.strip_prefix('/'))
            .is_some_and(|version| {
                version.len() == 32 && version.bytes().all(|b| b.is_ascii_hexdigit())
            })
    }

    fn call(&self, url: &str, operation: &str, value: &str) -> Result<WrappedKey, Rejection> {
        let token = crate::delegation::identity_token(
            &self.http,
            &self.identity,
            &self.identity_header,
            self.client_id.as_deref(),
            "https://vault.azure.net",
        )
        .map_err(|_| Rejection::Unavailable)?;
        let body = serde_json::json!({"alg": "RSA-OAEP-256", "value": value}).to_string();
        let mut response = self
            .http
            .post(format!("{url}/{operation}?api-version=7.4"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .send(body.as_bytes())
            .map_err(|_| Rejection::Unavailable)?;
        let text = response
            .body_mut()
            .with_config()
            .limit(8192)
            .read_to_string()
            .map_err(|_| Rejection::Unavailable)?;
        let key: WrappedKey = serde_json::from_str(&text).map_err(|_| Rejection::Unavailable)?;
        // A stored or returned identifier may only select a version of the configured key.
        if self.key_version(&key.kid) {
            Ok(key)
        } else {
            Err(Rejection::Unavailable)
        }
    }
}
