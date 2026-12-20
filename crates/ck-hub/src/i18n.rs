//! The languages of the page. One catalogue per language under `page/i18n`; English is the source and
//! the default. To add a language: copy `en.json`, translate it, and add it to `CATALOGUES`.

use std::collections::HashMap;
use std::sync::OnceLock;

use axum::body::{Body, HttpBody, to_bytes};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE, COOKIE};
use axum::http::{HeaderMap, Request};
use axum::middleware::Next;
use axum::response::Response;

/// Every language the page offers, English first. The page shows them in this order.
pub(crate) const CATALOGUES: [(&str, &str); 2] = [
    ("en", include_str!("page/i18n/en.json")),
    ("ro", include_str!("page/i18n/ro.json")),
];

/// The cookie the page's language switch sets.
const LANG_COOKIE: &str = "ck_lang";

/// Server texts are keyed `server.*`; their English text is the exact text the Hub sends.
const SERVER_PREFIX: &str = "server.";

/// An error answer is a short JSON object; anything bigger is passed through untranslated.
const MAX_ERROR_BYTES: usize = 64 * 1024;

fn parsed() -> &'static [(&'static str, HashMap<String, String>)] {
    static ALL: OnceLock<Vec<(&'static str, HashMap<String, String>)>> = OnceLock::new();
    ALL.get_or_init(|| {
        CATALOGUES
            .iter()
            .map(|(lang, json)| {
                (
                    *lang,
                    serde_json::from_str(json).expect("a catalogue is a flat JSON object"),
                )
            })
            .collect()
    })
}

/// `/assets/i18n.js`: every catalogue, then `t()` and `tn()` (page/i18n.js), which pick the chosen one.
pub(crate) fn script() -> &'static str {
    static JS: OnceLock<String> = OnceLock::new();
    JS.get_or_init(|| {
        let mut js = String::from("window.CK_TEXTS={");
        for (i, (lang, json)) in CATALOGUES.iter().enumerate() {
            if i > 0 {
                js.push(',');
            }
            js.push('"');
            js.push_str(lang);
            js.push_str("\":");
            js.push_str(json.trim());
        }
        js.push_str("};\n");
        js.push_str(include_str!("page/i18n.js"));
        js
    })
}

/// The language the visitor chose, or English. Only a language with a catalogue is returned.
pub(crate) fn lang_of(headers: &HeaderMap) -> &'static str {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().strip_prefix(LANG_COOKIE)?.strip_prefix('='))
        .find_map(|code| CATALOGUES.iter().find(|(lang, _)| *lang == code))
        .map_or("en", |(lang, _)| *lang)
}

/// The text the Hub sends, in `lang`. Texts with no `server.*` entry stay as they are.
pub(crate) fn server_text(lang: &str, english: &str) -> Option<&'static str> {
    static KEYS: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    let keys = KEYS.get_or_init(|| {
        parsed()[0]
            .1
            .iter()
            .filter(|(key, _)| key.starts_with(SERVER_PREFIX))
            .map(|(key, text)| (text.as_str(), key.as_str()))
            .collect()
    });
    let key = keys.get(english)?;
    let (_, catalogue) = parsed().iter().find(|(code, _)| *code == lang)?;
    catalogue.get(*key).map(String::as_str)
}

/// Puts the `error` text of a JSON error answer in the visitor's language. Every other answer is
/// untouched, so a download or a page is never read into memory.
pub(crate) async fn translate_errors(request: Request<Body>, next: Next) -> Response {
    let lang = lang_of(request.headers());
    let response = next.run(request).await;
    let is_json = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"));
    if lang == "en" || response.status().is_success() || !is_json {
        return response;
    }
    // Only a body of known, small size is read: a stream or a big answer passes through whole.
    let small = response
        .body()
        .size_hint()
        .exact()
        .is_some_and(|len| len <= MAX_ERROR_BYTES as u64);
    if !small {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_ERROR_BYTES).await else {
        // Cannot happen for a body of known size under the limit; an empty answer beats a panic.
        parts.headers.remove(CONTENT_LENGTH);
        return Response::from_parts(parts, Body::empty());
    };
    let mut value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Response::from_parts(parts, Body::from(bytes)),
    };
    let Some(text) = value
        .get("error")
        .and_then(|error| error.as_str())
        .and_then(|english| server_text(lang, english))
    else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    value["error"] = serde_json::Value::from(text);
    parts.headers.remove(CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(value.to_string()))
}

#[cfg(test)]
mod tests;
