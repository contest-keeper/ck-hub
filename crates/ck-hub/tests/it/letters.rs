//! What every mail of the Hub holds, whatever people put into names and addresses.

use std::sync::Arc;

use ck_hub::{Hub, Mail, Mailer, MemoryMailer, PasswordCost, Registry, Role, Store};
use ck_hub::{link_base, token_after};
use time::OffsetDateTime;

use crate::cosmos_fixture::TestCosmos;

const PASSWORD: &str = "correct horse battery";
const HUB: &str = "https://hub.example";
const LEGAL: &str = "https://www.example/legal";
const SUPPORT: &str = "support@contestkeeper.com";
/// Both pass the Hub's own checks of an address.
const HOSTILE_OWNER: &str = "<img/src=x/onerror=alert(1)>&\"'@example.org";
const HOSTILE_NAME: &str =
    "<script>alert(1)</script>\r\nBcc: x@example.net\r\n\r\n\u{202e}\"'><a href=//evil>";

/// Every kind of mail once, sent by the Hub itself.
fn every_mail(owner: &str, name: &str, legal: Option<&str>) -> Option<Vec<Mail>> {
    let mailer = Arc::new(MemoryMailer::default());
    let store = Arc::new(TestCosmos::new()?);
    let mut hub = Hub::new(
        Registry::empty(),
        Arc::clone(&store) as Arc<dyn Store>,
        None,
        Box::new(OffsetDateTime::now_utc),
    )
    .with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    })
    .with_mail(
        Arc::clone(&mailer) as Arc<dyn Mailer>,
        "https://hub.example/",
    );
    if let Some(legal) = legal {
        hub = hub.with_legal_url(legal);
    }
    let user = hub.create_user(owner, PASSWORD).expect("owner");
    // Past the Hub's check of a name, as a store filled some other way could be.
    let organization = store
        .create_organization("hostile", name)
        .expect("store")
        .expect("organization");
    store
        .add_member(&organization.id, &user.id, Role::Owner)
        .expect("member");
    store.set_staff(&user.id, true).expect("staff");
    let session = hub.login(owner, PASSWORD).expect("login").0;
    // Staff need two-factor on; the session was opened before, so it is unaffected.
    store.set_totp(&user.id, Some("sealed")).expect("totp");

    hub.register_account("new@example.org", PASSWORD)
        .expect("verify");
    hub.register_account(owner, PASSWORD).expect("already");
    hub.invite(&session, "hostile", owner, Role::Viewer)
        .expect("already a member");
    hub.invite(&session, "hostile", "guest@example.org", Role::Admin)
        .expect("invitation");
    hub.staff_create_organization(&session, "second", "Second", "first@example.org")
        .expect("owner invitation");
    hub.request_password_reset("new@example.org")
        .expect("reset");
    let reset = mailer.last_to("new@example.org").expect("reset mail");
    hub.reset_password(
        &token_after(&reset.body, "#reset=").expect("token"),
        "a brand new password",
    )
    .expect("changed");
    Some(mailer.sent())
}

/// The addresses the HTML links to.
fn targets(html: &str) -> Vec<&str> {
    html.split("href=\"")
        .skip(1)
        .map(|rest| rest.split('"').next().expect("a closing quote"))
        .collect()
}

#[test]
fn every_mail_is_english_only_links_only_to_the_configured_addresses_and_loads_nothing() {
    let Some(mails) = every_mail("owner@example.org", "Example School", Some(LEGAL)) else {
        return;
    };
    assert_eq!(mails.len(), 7, "one of each kind");
    for mail in &mails {
        let subject = &mail.subject;
        assert!(mail.html.contains("lang=\"en\""), "{subject}");
        assert!(!mail.html.contains("lang=\"ro\""), "{subject}");
        for romanian in ["Aveți", "Ați", "Confidențialitate", "Termeni", " / "] {
            assert!(
                !mail.subject.contains(romanian)
                    && !mail.body.contains(romanian)
                    && !mail.html.contains(romanian),
                "{subject}: {romanian}"
            );
        }
        assert_eq!(mail.reply_to.as_deref(), Some(SUPPORT), "{subject}");
        assert!(mail.body.contains(SUPPORT), "{subject}");
        for target in targets(&mail.html) {
            assert!(
                target == format!("mailto:{SUPPORT}")
                    || target.starts_with(&format!("{HUB}/"))
                    || target.starts_with(&format!("{LEGAL}/")),
                "{subject}: {target}"
            );
        }
        for part in [&mail.body, &mail.html] {
            assert!(part.contains(&format!("{LEGAL}/privacy/")), "{subject}");
            assert!(part.contains(&format!("{LEGAL}/terms/")), "{subject}");
            for (at, _) in part.match_indices("http") {
                let rest = &part[at..];
                assert!(
                    rest.starts_with(HUB) || rest.starts_with(LEGAL),
                    "{subject}: {rest:.60}"
                );
            }
        }
        for loads in ["<img", "<script", "<link", "<iframe", "src=", "url("] {
            assert!(!mail.html.contains(loads), "{subject}: {loads}");
        }
    }
    let Some(mails) = every_mail("owner@example.org", "Example School", None) else {
        return;
    };
    for mail in mails {
        assert!(!mail.body.contains("/privacy/"), "{}", mail.subject);
        assert!(!mail.html.contains("/privacy/"), "{}", mail.subject);
    }
}

#[test]
fn hostile_names_and_addresses_add_no_markup_and_no_lines() {
    let Some(mails) = every_mail(HOSTILE_OWNER, HOSTILE_NAME, Some(LEGAL)) else {
        return;
    };
    let mut named = 0;
    for mail in &mails {
        let subject = &mail.subject;
        assert!(
            !subject.chars().any(|c| c.is_control() || c == '\u{202e}'),
            "{subject:?}"
        );
        assert!(subject.chars().count() < 160, "{subject}");
        assert!(!mail.body.contains("\nBcc:"), "{subject}");
        assert!(!mail.body.contains(['\r', '\u{202e}']), "{subject}");
        for markup in ["<script", "<img", "<a href=//", "\u{202e}"] {
            assert!(!mail.html.contains(markup), "{subject}: {markup}");
        }
        for target in targets(&mail.html) {
            assert!(
                target == format!("mailto:{SUPPORT}")
                    || target.starts_with(HUB)
                    || target.starts_with(LEGAL),
                "{subject}: {target}"
            );
        }
        named += usize::from(mail.html.contains("&lt;script&gt;"));
    }
    assert_eq!(
        named, 2,
        "the notice and the invitation show the name as text"
    );
}

#[test]
fn a_changed_password_is_told_even_when_the_mail_limit_is_used_up_and_nothing_prints_a_token() {
    let Some(store) = TestCosmos::new().map(Arc::new) else {
        return;
    };
    let mailer = Arc::new(MemoryMailer::default());
    let hub = Hub::new(
        Registry::empty(),
        store,
        None,
        Box::new(OffsetDateTime::now_utc),
    )
    .with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    })
    .with_mail(Arc::clone(&mailer) as Arc<dyn Mailer>, HUB);
    hub.create_user("ana@example.org", PASSWORD).expect("ana");
    for _ in 0..ck_hub::MAX_MAILS_PER_ADDRESS {
        hub.request_password_reset("ana@example.org")
            .expect("asked");
    }
    let reset = mailer.last_to("ana@example.org").expect("a mail");
    let token = token_after(&reset.body, "#reset=").expect("token");
    assert!(!format!("{reset:?}").contains(&token));
    hub.reset_password(&token, "a brand new password")
        .expect("reset");
    let notice = mailer.last_to("ana@example.org").expect("a notice");
    assert!(
        notice.subject.contains("password was changed"),
        "{notice:?}"
    );
    assert!(!notice.body.contains(&token) && !notice.html.contains(&token));
}

#[test]
fn only_addresses_that_make_safe_links_are_accepted() {
    assert_eq!(
        link_base("https://hub.example/", true),
        Ok("https://hub.example".to_owned())
    );
    assert!(link_base("http://127.0.0.1:8088", true).is_ok());
    assert!(link_base("http://[::1]:8088", true).is_ok());
    assert!(link_base("http://10.0.2.2:8088", false).is_ok());
    for bad in [
        "http://10.0.2.2:8088",
        "http://localhost.example",
        "http://localhost@evil.example",
        "hub.example",
        "javascript://hub.example",
        "https://",
        "https://hub.example:not-a-port",
        "https://hub.example/?next=",
        "https://hub.example/#",
        "https://hub.example/a b",
        "https://hub.example/\"",
    ] {
        assert!(link_base(bad, true).is_err(), "{bad}");
    }
}
