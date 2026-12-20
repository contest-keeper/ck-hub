use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::routing::get;
use tower::ServiceExt;

use super::*;

const PLURAL_FORMS: [&str; 6] = ["zero", "one", "two", "few", "many", "other"];

fn catalogue(json: &str) -> BTreeMap<String, String> {
    serde_json::from_str(json).expect("a catalogue is a flat JSON object of strings")
}

/// `key.one` and the other forms of a counted text are one entry, `key`.
fn base(key: &str) -> &str {
    match key.rsplit_once('.') {
        Some((head, form)) if PLURAL_FORMS.contains(&form) => head,
        _ => key,
    }
}

fn placeholders(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('}') else { break };
        if rest[..end]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            found.insert(rest[..end].to_owned());
        }
        rest = &rest[end + 1..];
    }
    found
}

fn page_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/page")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The page's source files: every text the page shows is looked up from one of these.
fn page_sources() -> Vec<(String, String)> {
    ["app.js", "theme.js", "index.html", "not_found.html"]
        .iter()
        .map(|name| (name.to_string(), read(&page_dir().join(name))))
        .collect()
}

/// The keys a source asks for by name: `t("…")`, `tn("…")` and `data-t…="…"`.
fn asked(source: &str) -> BTreeSet<(String, bool)> {
    let mut found = BTreeSet::new();
    for (needle, counted) in [("t(\"", false), ("tn(\"", true), ("data-t", false)] {
        for (at, _) in source.match_indices(needle) {
            let before = source[..at].chars().next_back();
            if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
                continue;
            }
            let rest = &source[at + needle.len()..];
            let rest = if needle == "data-t" {
                let Some(eq) = rest.find("=\"") else { continue };
                // `data-t="…"` or `data-t-title="…"`, not `data-tile`.
                if !(eq == 0 || rest.starts_with('-'))
                    || !rest[..eq]
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c == '-')
                {
                    continue;
                }
                &rest[eq + 2..]
            } else {
                rest
            };
            if let Some(end) = rest.find('"') {
                found.insert((rest[..end].to_owned(), counted));
            }
        }
    }
    found
}

fn rust_sources(dir: &Path, into: &mut String) {
    for entry in std::fs::read_dir(dir).expect("read src") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            rust_sources(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs")
            && !path.ends_with("tests.rs")
            && !path.ends_with("i18n.rs")
        {
            // Only the code the server runs: a text that only a test mentions is not sent.
            let text = read(&path);
            into.push_str(text.split("#[cfg(test)]\nmod tests {").next().unwrap_or(""));
        }
    }
}

#[test]
fn every_language_has_every_text_with_the_same_placeholders() {
    let en = catalogue(CATALOGUES[0].1);
    assert_eq!(
        CATALOGUES[0].0, "en",
        "English is the source and comes first"
    );
    let en_bases: BTreeSet<&str> = en.keys().map(|k| base(k)).collect();
    for (lang, json) in CATALOGUES {
        let texts = catalogue(json);
        for meta in ["lang.name", "lang.locale", "lang.plurals"] {
            assert!(texts.contains_key(meta), "{lang}: {meta} is missing");
        }
        let forms: BTreeSet<&str> = texts["lang.plurals"].split(' ').collect();
        assert!(
            forms.contains("other"),
            "{lang}: every language has the form `other`"
        );
        let bases: BTreeSet<&str> = texts.keys().map(|k| base(k)).collect();
        let missing: Vec<_> = en_bases.difference(&bases).collect();
        let extra: Vec<_> = bases.difference(&en_bases).collect();
        assert!(missing.is_empty(), "{lang} lacks: {missing:?}");
        assert!(extra.is_empty(), "{lang} has keys English lacks: {extra:?}");
        for (key, text) in &texts {
            assert!(!text.trim().is_empty(), "{lang}: {key} is empty");
            // Romanian is written with the comma below (ș ț), never the cedilla (ş ţ).
            assert!(
                !text.contains(['ş', 'ţ', 'Ş', 'Ţ']),
                "{lang}: {key} uses a cedilla"
            );
            let b = base(key);
            if b != key {
                let form = &key[b.len() + 1..];
                assert!(forms.contains(form), "{lang}: {key}: not one of its forms");
            }
            let mut allowed: BTreeSet<String> = en
                .iter()
                .filter(|(k, _)| base(k) == b)
                .flat_map(|(_, t)| placeholders(t))
                .collect();
            if b != key {
                allowed.insert("n".to_owned());
            }
            let used = placeholders(text);
            assert!(
                used.is_subset(&allowed),
                "{lang}: {key} has placeholders English lacks: {used:?} vs {allowed:?}"
            );
        }
        for b in bases.iter().filter(|b| !texts.contains_key(**b)) {
            for form in &forms {
                assert!(
                    texts.contains_key(&format!("{b}.{form}")),
                    "{lang}: {b}.{form} is missing"
                );
            }
        }
        for (key, text) in en.iter().filter(|(k, _)| base(k) == k.as_str()) {
            assert_eq!(
                placeholders(text),
                placeholders(&texts[key]),
                "{lang}: {key} has other placeholders than English"
            );
        }
    }
}

#[test]
fn every_text_the_page_asks_for_exists_and_every_text_is_used() {
    let en = catalogue(CATALOGUES[0].1);
    let sources = page_sources();
    for (name, source) in &sources {
        for (key, counted) in asked(source) {
            if counted {
                assert!(
                    en.contains_key(&format!("{key}.other")),
                    "{name} counts {key}, which has no `.other`"
                );
            } else {
                assert!(
                    en.contains_key(&key),
                    "{name} asks for {key}, which is not in en.json"
                );
            }
        }
    }
    let unused: Vec<_> = en
        .keys()
        .map(|k| base(k))
        .filter(|k| !k.starts_with("lang.") && !k.starts_with(SERVER_PREFIX))
        .filter(|k| !sources.iter().any(|(_, s)| s.contains(&format!("\"{k}\""))))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    assert!(unused.is_empty(), "keys no page uses: {unused:?}");
}

#[test]
fn every_server_text_is_one_the_hub_sends() {
    let mut code = String::new();
    rust_sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut code,
    );
    let en = catalogue(CATALOGUES[0].1);
    for (key, text) in en.iter().filter(|(k, _)| k.starts_with(SERVER_PREFIX)) {
        let literal = format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
        let raw = format!("r#\"{text}\"#");
        assert!(
            code.contains(&literal) || code.contains(&raw),
            "{key}: the Hub never sends {literal}"
        );
    }
}

#[test]
fn the_language_comes_only_from_a_known_cookie_value() {
    let with = |cookie: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, cookie.parse().expect("header"));
        lang_of(&headers)
    };
    assert_eq!(lang_of(&HeaderMap::new()), "en");
    assert_eq!(with("ck_lang=ro"), "ro");
    assert_eq!(with("ck_session=x; ck_lang=ro"), "ro");
    for hostile in [
        "ck_lang=xx",
        "ck_lang=RO",
        "ck_lang=../ro",
        "ck_lang=",
        "xck_lang=ro",
    ] {
        assert_eq!(with(hostile), "en", "{hostile}");
    }
}

#[tokio::test]
async fn an_error_answer_comes_back_in_the_chosen_language() {
    let en = catalogue(CATALOGUES[0].1);
    let ro = catalogue(CATALOGUES[1].1);
    let (key, english) = en
        .iter()
        .find(|(k, _)| k.starts_with(SERVER_PREFIX))
        .expect("at least one server text");
    let sent = english.clone();
    let app = Router::new()
        .route(
            "/",
            get(move || {
                let sent = sent.clone();
                async move {
                    (
                        StatusCode::BAD_REQUEST,
                        axum::Json(serde_json::json!({ "error": sent, "field": 1 })),
                    )
                }
            }),
        )
        .layer(axum::middleware::from_fn(translate_errors));
    let ask = |cookie: Option<&str>| {
        let mut request = Request::builder().uri("/");
        if let Some(cookie) = cookie {
            request = request.header(COOKIE, cookie);
        }
        app.clone()
            .oneshot(request.body(Body::empty()).expect("request"))
    };
    let body = |response: Response| async move {
        let bytes = to_bytes(response.into_body(), 1 << 16).await.expect("body");
        serde_json::from_slice::<serde_json::Value>(&bytes).expect("json")
    };
    let answer = body(ask(Some("ck_lang=ro")).await.expect("answer")).await;
    assert_eq!(answer["error"], ro[key].as_str());
    assert_eq!(answer["field"], 1, "the rest of the answer is kept");
    let answer = body(ask(None).await.expect("answer")).await;
    assert_eq!(answer["error"], english.as_str());
}
