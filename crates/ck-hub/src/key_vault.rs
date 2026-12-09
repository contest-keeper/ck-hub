//! Wraps data-encryption keys using the Hub's managed identity.

use std::time::Duration as StdDuration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::hub::Rejection;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WrappedKey {
    pub(crate) kid: String,
    pub(crate) value: String,
}

pub(crate) enum KeyWrapping {
    Vault(KeyVault),
    #[cfg(feature = "cosmos-emulator")]
    Emulator(Box<crate::SecretBox>),
}

impl KeyWrapping {
    pub(crate) fn wrap(&self, aad: &str, value: &str) -> Result<WrappedKey, Rejection> {
        match self {
            Self::Vault(vault) => {
                let _ = aad;
                vault.wrap(value)
            }
            #[cfg(feature = "cosmos-emulator")]
            Self::Emulator(key) => Ok(WrappedKey {
                kid: "local-emulator".to_owned(),
                value: key.seal(aad, value).ok_or(Rejection::Unavailable)?,
            }),
        }
    }

    pub(crate) fn unwrap(&self, aad: &str, wrapped: &WrappedKey) -> Result<String, Rejection> {
        match self {
            Self::Vault(vault) => {
                let _ = aad;
                vault.unwrap(wrapped)
            }
            #[cfg(feature = "cosmos-emulator")]
            Self::Emulator(key) if wrapped.kid == "local-emulator" => {
                key.open(aad, &wrapped.value).ok_or(Rejection::Unavailable)
            }
            #[cfg(feature = "cosmos-emulator")]
            Self::Emulator(_) => Err(Rejection::Unavailable),
        }
    }
}

#[derive(Deserialize)]
struct KeyBundle {
    key: KeyId,
}

#[derive(Deserialize)]
struct KeyId {
    kid: String,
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
        let missing = |_| "the managed identity endpoint is required to wrap data keys".to_owned();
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
        let authorization = self.authorization()?;
        let response = self
            .http
            .get(format!("{}?api-version=7.4", self.key_url))
            .header("authorization", &authorization)
            .call()
            .map_err(|_| Rejection::Unavailable)?;
        let bundle: KeyBundle = read_json(response)?;
        // Resolve once, then wrap with that exact version even if the Vault rotates the key.
        if !self.key_version(&bundle.key.kid) {
            return Err(Rejection::Unavailable);
        }
        self.call(&bundle.key.kid, "wrapkey", &authorization, value)
    }

    pub(crate) fn unwrap(&self, envelope: &WrappedKey) -> Result<String, Rejection> {
        if !self.key_version(&envelope.kid) {
            return Err(Rejection::Unavailable);
        }
        let authorization = self.authorization()?;
        Ok(self
            .call(&envelope.kid, "unwrapkey", &authorization, &envelope.value)?
            .value)
    }

    fn key_version(&self, kid: &str) -> bool {
        kid.strip_prefix(&self.key_url)
            .and_then(|suffix| suffix.strip_prefix('/'))
            .is_some_and(|version| {
                version.len() == 32 && version.bytes().all(|b| b.is_ascii_hexdigit())
            })
    }

    fn authorization(&self) -> Result<String, Rejection> {
        let token = crate::delegation::identity_token(
            &self.http,
            &self.identity,
            &self.identity_header,
            self.client_id.as_deref(),
            "https://vault.azure.net",
        )
        .map_err(|_| Rejection::Unavailable)?;
        Ok(format!("Bearer {token}"))
    }

    fn call(
        &self,
        url: &str,
        operation: &str,
        authorization: &str,
        value: &str,
    ) -> Result<WrappedKey, Rejection> {
        let body = serde_json::json!({"alg": "RSA-OAEP-256", "value": value}).to_string();
        let response = self
            .http
            .post(format!("{url}/{operation}?api-version=7.4"))
            .header("authorization", authorization)
            .header("content-type", "application/json")
            .send(body.as_bytes())
            .map_err(|_| Rejection::Unavailable)?;
        let key: WrappedKey = read_json(response)?;
        if key.kid == url {
            Ok(key)
        } else {
            Err(Rejection::Unavailable)
        }
    }
}

fn read_json<T: DeserializeOwned>(
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<T, Rejection> {
    let text = response
        .body_mut()
        .with_config()
        .limit(8192)
        .read_to_string()
        .map_err(|_| Rejection::Unavailable)?;
    serde_json::from_str(&text).map_err(|_| Rejection::Unavailable)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    fn answer(listener: &TcpListener, start: &str, body: &str) {
        let (mut stream, _) = listener.accept().expect("connection");
        stream
            .set_read_timeout(Some(StdDuration::from_secs(2)))
            .expect("timeout");
        let mut reader = BufReader::new(&stream);
        let mut first = String::new();
        reader.read_line(&mut first).expect("request line");
        assert!(first.starts_with(start), "wrong Key Vault method or URL");
        let mut line = String::new();
        let mut size = 0;
        loop {
            line.clear();
            if reader.read_line(&mut line).expect("header") == 0 || line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                size = value.trim().parse::<usize>().expect("content length");
            }
        }
        let mut request_body = vec![0; size];
        reader.read_exact(&mut request_body).expect("body");
        if start.starts_with("POST") {
            let payload: serde_json::Value =
                serde_json::from_slice(&request_body).expect("wrap JSON");
            assert_eq!(payload["alg"], "RSA-OAEP-256");
            assert_eq!(payload["value"], "data-key");
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).expect("response");
    }

    fn mock() -> (TcpListener, KeyVault, String) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = format!("http://{}", listener.local_addr().expect("address"));
        let key_url = format!("{address}/keys/org-data-kek");
        let kid = format!("{key_url}/{}", "1".repeat(32));
        (
            listener,
            KeyVault {
                key_url,
                identity: format!("{address}/identity"),
                identity_header: "test-identity-header".to_owned(),
                client_id: None,
                http: ureq::Agent::config_builder()
                    .timeout_global(Some(StdDuration::from_secs(2)))
                    .max_redirects(0)
                    .build()
                    .into(),
            },
            kid,
        )
    }

    #[test]
    fn wrapping_resolves_the_latest_key_version_before_posting() {
        let (listener, vault, kid) = mock();
        let reply_kid = kid.clone();
        let server = thread::spawn(move || {
            answer(
                &listener,
                "GET /identity?",
                r#"{"access_token":"test-access"}"#,
            );
            let resolved = serde_json::json!({"key": {"kid": reply_kid}}).to_string();
            answer(&listener, "GET /keys/org-data-kek?api-version=", &resolved);
            let wrapped = serde_json::json!({"kid": reply_kid, "value": "wrapped-key"}).to_string();
            answer(
                &listener,
                &format!(
                    "POST /keys/org-data-kek/{}/wrapkey?api-version=",
                    "1".repeat(32)
                ),
                &wrapped,
            );
        });
        let result = vault.wrap("data-key").expect("wrapped key");
        server.join().expect("request sequence");
        assert_eq!(result.kid, kid);
        assert_eq!(result.value, "wrapped-key");
    }

    #[test]
    fn wrapping_refuses_a_key_id_from_another_vault() {
        let (listener, vault, _) = mock();
        let escaped = TcpListener::bind("127.0.0.1:0").expect("another vault");
        let kid = format!(
            "http://{}/keys/org-data-kek/{}",
            escaped.local_addr().expect("address"),
            "1".repeat(32)
        );
        let server = thread::spawn(move || {
            answer(
                &listener,
                "GET /identity?",
                r#"{"access_token":"test-access"}"#,
            );
            let resolved = serde_json::json!({"key": {"kid": kid}}).to_string();
            answer(&listener, "GET /keys/org-data-kek?api-version=", &resolved);
        });
        assert!(vault.wrap("data-key").is_err());
        server.join().expect("request sequence");
        escaped.set_nonblocking(true).expect("nonblocking");
        assert_eq!(
            escaped.accept().expect_err("no connection").kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
