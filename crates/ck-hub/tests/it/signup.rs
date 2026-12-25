use std::sync::{Arc, Mutex};

use ck_hub::{
    Hub, LoginError, MAIL_WINDOW_SECONDS, MAX_FAILED_LOGINS, MAX_MAILS_PER_ADDRESS, Mail, Mailer,
    MemoryMailer, PasswordCost, Registry, SignupError, TokenError, VERIFY_LIFETIME_HOURS,
    token_after,
};
use time::{Duration, OffsetDateTime};

use crate::cosmos_fixture::TestCosmos;

const PASSWORD: &str = "correct horse battery";
const NEW: &str = "newcomer@example.org";

struct Setup {
    hub: Arc<Hub>,
    mailer: Arc<MemoryMailer>,
    now: Arc<Mutex<OffsetDateTime>>,
}

impl Setup {
    fn advance(&self, by: Duration) {
        *self.now.lock().expect("clock") += by;
    }

    fn link_token(&self, to: &str, marker: &str) -> String {
        let mail = self.mailer.last_to(to).expect("a mail");
        token_after(&mail.body, marker).expect("a token in the mail")
    }
}

fn hub_with(now: &Arc<Mutex<OffsetDateTime>>) -> Option<Hub> {
    let store = Arc::new(TestCosmos::new()?);
    let clock = {
        let now = Arc::clone(now);
        Box::new(move || *now.lock().expect("clock"))
    };
    Some(
        Hub::new(Registry::empty(), store, None, clock).with_password_cost(PasswordCost {
            memory_kib: 8,
            passes: 1,
        }),
    )
}

fn setup() -> Option<Setup> {
    let now = Arc::new(Mutex::new(
        "2026-11-12T10:00:00Z"
            .parse::<ck_protocol::Timestamp>()
            .expect("time")
            .as_offset_date_time(),
    ));
    let mailer = Arc::new(MemoryMailer::default());
    let hub = hub_with(&now)?.with_mail(
        Arc::clone(&mailer) as Arc<dyn Mailer>,
        "https://hub.example/",
    );
    Some(Setup {
        hub: Arc::new(hub),
        mailer,
        now,
    })
}

#[test]
fn registering_sends_a_link_and_the_account_cannot_log_in_until_it_is_used() {
    let Some(s) = setup() else { return };
    s.hub.register_account(NEW, PASSWORD).expect("registered");
    assert_eq!(
        s.hub.login(NEW, PASSWORD).err(),
        Some(LoginError::NotVerified)
    );
    let mail = s.mailer.last_to(NEW).expect("a mail");
    assert!(mail.body.contains("https://hub.example/#verify="));
    s.hub
        .verify_email(&s.link_token(NEW, "#verify="), PASSWORD)
        .expect("verified");
    assert_eq!(s.hub.login(NEW, PASSWORD).err(), Some(LoginError::Pending));
}

#[test]
fn the_hourly_clean_up_removes_an_account_nobody_confirmed_without_another_sign_up() {
    let Some(s) = setup() else { return };
    s.hub.register_account(NEW, PASSWORD).expect("registered");
    s.advance(Duration::hours(47));
    s.hub.purge_expired().expect("purged");
    assert_eq!(
        s.hub.login(NEW, PASSWORD).err(),
        Some(LoginError::NotVerified)
    );
    s.advance(Duration::hours(2));
    s.hub.purge_expired().expect("purged");
    assert_eq!(
        s.hub.login(NEW, PASSWORD).err(),
        Some(LoginError::BadCredentials)
    );
}

#[test]
fn a_confirmed_account_nobody_approved_is_removed_after_thirty_days() {
    let Some(s) = setup() else { return };
    s.hub.register_account(NEW, PASSWORD).expect("registered");
    s.hub
        .verify_email(&s.link_token(NEW, "#verify="), PASSWORD)
        .expect("verified");
    s.advance(Duration::days(29));
    s.hub.purge_expired().expect("purged");
    assert_eq!(s.hub.login(NEW, PASSWORD).err(), Some(LoginError::Pending));
    s.advance(Duration::days(2));
    s.hub.purge_expired().expect("purged");
    assert_eq!(
        s.hub.login(NEW, PASSWORD).err(),
        Some(LoginError::BadCredentials)
    );
    // The address is free again.
    s.hub
        .register_account(NEW, PASSWORD)
        .expect("registered again");
}

#[test]
fn a_waiting_account_that_was_given_a_membership_is_not_removed() {
    let Some(s) = setup() else { return };
    s.hub
        .create_user("owner@example.org", PASSWORD)
        .expect("owner");
    s.hub
        .create_organization("club", "Club", "owner@example.org")
        .expect("organization");
    s.hub.register_account(NEW, PASSWORD).expect("registered");
    s.hub
        .verify_email(&s.link_token(NEW, "#verify="), PASSWORD)
        .expect("verified");
    s.hub
        .add_member("club", NEW, ck_hub::Role::Viewer)
        .expect("member");
    s.advance(Duration::days(31));
    s.hub.purge_expired().expect("purged");
    assert!(s.hub.login(NEW, PASSWORD).is_ok());
}

#[test]
fn a_wrong_password_is_still_a_wrong_password_for_an_unverified_account() {
    let Some(s) = setup() else { return };
    s.hub.register_account(NEW, PASSWORD).expect("registered");
    assert_eq!(
        s.hub.login(NEW, "not the password!!").err(),
        Some(LoginError::BadCredentials)
    );
}

#[test]
fn a_verification_link_works_once_and_not_after_a_day() {
    let Some(s) = setup() else { return };
    s.hub.register_account(NEW, PASSWORD).expect("registered");
    let token = s.link_token(NEW, "#verify=");
    s.hub.verify_email(&token, PASSWORD).expect("first use");
    assert_eq!(
        s.hub.verify_email(&token, PASSWORD),
        Err(TokenError::Invalid)
    );

    s.hub
        .register_account("late@example.org", PASSWORD)
        .expect("registered");
    let late = s.link_token("late@example.org", "#verify=");
    s.advance(Duration::hours(VERIFY_LIFETIME_HOURS) + Duration::seconds(1));
    assert_eq!(
        s.hub.verify_email(&late, PASSWORD),
        Err(TokenError::Invalid)
    );
}

#[test]
fn registering_validates_input_and_needs_a_mailer() {
    let Some(s) = setup() else { return };
    assert_eq!(
        s.hub.register_account("nope", PASSWORD),
        Err(SignupError::BadEmail)
    );
    assert_eq!(
        s.hub.register_account(NEW, "short"),
        Err(SignupError::PasswordTooShort)
    );
    assert_eq!(s.mailer.sent(), Vec::<Mail>::new());

    let Some(bare) = hub_with(&s.now) else { return };
    assert_eq!(
        bare.register_account(NEW, PASSWORD),
        Err(SignupError::MailNotSetUp)
    );
    assert_eq!(
        bare.request_password_reset(NEW),
        Err(SignupError::MailNotSetUp)
    );
}

#[test]
fn registering_a_known_address_looks_the_same_and_never_changes_the_account() {
    let Some(s) = setup() else { return };
    s.hub.create_user("ana@example.org", PASSWORD).expect("ana");
    s.hub
        .register_account("ana@example.org", "another long password")
        .expect("same answer");
    let mail = s.mailer.last_to("ana@example.org").expect("a mail");
    assert!(
        !mail.body.contains("#verify="),
        "a confirmed account gets a notice, not a link"
    );
    assert!(s.hub.login("ana@example.org", PASSWORD).is_ok());
    assert_eq!(
        s.hub
            .login("ana@example.org", "another long password")
            .err(),
        Some(LoginError::BadCredentials)
    );
}

#[test]
fn a_password_a_stranger_signed_up_with_never_opens_the_account() {
    let Some(s) = setup() else { return };
    // The stranger signs up with someone else's address first, the owner of the address after.
    let strangers = "a password of a stranger";
    s.hub.register_account(NEW, strangers).expect("first");
    let first = s.link_token(NEW, "#verify=");
    s.hub.register_account(NEW, PASSWORD).expect("second");
    let second = s.link_token(NEW, "#verify=");
    assert_ne!(first, second);
    assert_eq!(
        s.hub.verify_email(&first, PASSWORD),
        Err(TokenError::Invalid),
        "the older link is replaced"
    );
    assert_eq!(
        s.hub.verify_email(&second, "short"),
        Err(TokenError::PasswordTooShort),
        "a mistyped password leaves the link usable"
    );
    s.hub.verify_email(&second, PASSWORD).expect("verified");
    assert_eq!(
        s.hub.login(NEW, strangers).err(),
        Some(LoginError::BadCredentials)
    );
    assert_eq!(s.hub.login(NEW, PASSWORD).err(), Some(LoginError::Pending));
}

#[test]
fn mail_is_limited_per_address_and_the_answer_does_not_change() {
    let Some(s) = setup() else { return };
    for _ in 0..MAX_MAILS_PER_ADDRESS + 2 {
        s.hub
            .register_account(NEW, PASSWORD)
            .expect("always the same answer");
    }
    assert_eq!(s.mailer.sent().len(), MAX_MAILS_PER_ADDRESS as usize);
    s.advance(Duration::seconds(MAIL_WINDOW_SECONDS + 1));
    s.hub.register_account(NEW, PASSWORD).expect("answer");
    assert_eq!(s.mailer.sent().len(), MAX_MAILS_PER_ADDRESS as usize + 1);
}

#[test]
fn a_reset_link_sets_a_new_password_ends_sessions_and_verifies() {
    let Some(s) = setup() else { return };
    s.hub.create_user("ana@example.org", PASSWORD).expect("ana");
    let (session, _) = s.hub.login("ana@example.org", PASSWORD).expect("login");
    s.hub
        .request_password_reset("ana@example.org")
        .expect("asked");
    let token = s.link_token("ana@example.org", "#reset=");
    assert_eq!(
        s.hub.reset_password(&token, "short"),
        Err(TokenError::PasswordTooShort)
    );
    s.hub
        .reset_password(&token, "a brand new password")
        .expect("reset");
    assert_eq!(
        s.hub.reset_password(&token, "a brand new password"),
        Err(TokenError::Invalid)
    );
    assert!(s.hub.account(&session).is_err(), "old sessions ended");
    assert!(s.hub.login("ana@example.org", PASSWORD).is_err());
    assert!(
        s.hub
            .login("ana@example.org", "a brand new password")
            .is_ok()
    );
}

#[test]
fn a_reset_for_an_unknown_address_sends_nothing_and_says_nothing() {
    let Some(s) = setup() else { return };
    s.hub
        .request_password_reset("ghost@example.org")
        .expect("same answer");
    assert_eq!(s.mailer.sent(), Vec::<Mail>::new());
}

#[test]
fn a_reset_clears_the_login_lockout_and_confirms_an_unverified_account() {
    let Some(s) = setup() else { return };
    s.hub.register_account(NEW, PASSWORD).expect("registered");
    s.hub.request_password_reset(NEW).expect("asked");
    let token = s.link_token(NEW, "#reset=");
    for _ in 0..MAX_FAILED_LOGINS {
        let _ = s.hub.login(NEW, "wrong wrong wrong");
    }
    assert_eq!(
        s.hub.login(NEW, PASSWORD).err(),
        Some(LoginError::TooManyAttempts)
    );
    s.hub
        .reset_password(&token, "a brand new password")
        .expect("reset");
    assert_eq!(
        s.hub.login(NEW, "a brand new password").err(),
        Some(LoginError::Pending)
    );
}

#[test]
fn unconfirmed_accounts_are_removed_after_two_days() {
    let Some(s) = setup() else { return };
    s.hub.register_account(NEW, PASSWORD).expect("registered");
    s.advance(Duration::hours(49));
    s.hub
        .register_account("someone@example.org", PASSWORD)
        .expect("purges as it goes");
    s.hub
        .register_account(NEW, "a different password")
        .expect("the address is free again");
    assert_eq!(
        s.hub.login(NEW, "a different password").err(),
        Some(LoginError::NotVerified),
        "a new account, with the new password"
    );
}

mod http {
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    async fn post(app: &Router, path: &str, body: serde_json::Value) -> (StatusCode, bool, String) {
        let request = Request::post(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request");
        let response = app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let cookie = response.headers().contains_key("set-cookie");
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (status, cookie, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn the_whole_sign_up_through_http() {
        let Some(s) = setup() else { return };
        let app = ck_hub::router(Arc::clone(&s.hub));
        let json = |email: &str, password: &str| serde_json::json!({ "email": email, "password": password });

        let (status, _, _) = post(&app, "/api/v1/register", json("nope", PASSWORD)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _, text) = post(&app, "/api/v1/register", json(NEW, "short")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(text.contains("12 characters"), "{text}");
        let (status, _, _) = post(&app, "/api/v1/register", json(NEW, PASSWORD)).await;
        assert_eq!(status, StatusCode::ACCEPTED);

        let (status, cookie, text) = post(&app, "/api/v1/login", json(NEW, PASSWORD)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!cookie, "no session before the email is confirmed");
        assert!(text.contains("confirm your email"), "{text}");

        let token = s.link_token(NEW, "#verify=");
        let (status, _, _) = post(
            &app,
            "/api/v1/verify-email",
            serde_json::json!({ "token": token, "password": PASSWORD }),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _, _) = post(
            &app,
            "/api/v1/verify-email",
            serde_json::json!({ "token": token, "password": PASSWORD }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, cookie, text) = post(&app, "/api/v1/login", json(NEW, PASSWORD)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!cookie, "no session before an administrator approves");
        assert!(text.contains("waiting for an administrator"), "{text}");
    }

    #[tokio::test]
    async fn reset_answers_the_same_for_every_address_and_a_short_password_keeps_the_link() {
        let Some(s) = setup() else { return };
        s.hub.create_user("ana@example.org", PASSWORD).expect("ana");
        let app = ck_hub::router(Arc::clone(&s.hub));
        let ask = |email: &str| serde_json::json!({ "email": email });
        let known = post(&app, "/api/v1/password-reset", ask("ana@example.org")).await;
        let unknown = post(&app, "/api/v1/password-reset", ask("ghost@example.org")).await;
        assert_eq!(known, unknown);
        assert_eq!(known.0, StatusCode::ACCEPTED);

        let token = s.link_token("ana@example.org", "#reset=");
        let (status, _, _) = post(
            &app,
            "/api/v1/password-reset/confirm",
            serde_json::json!({ "token": token, "password": "short" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _, _) = post(
            &app,
            "/api/v1/password-reset/confirm",
            serde_json::json!({ "token": token, "password": "a brand new password" }),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn one_source_cannot_keep_asking_for_mail() {
        let Some(s) = setup() else { return };
        let app = ck_hub::router(Arc::clone(&s.hub));
        let ask = |i: u32| serde_json::json!({ "email": format!("p{i}@example.org") });
        for i in 0..10 {
            let (status, _, _) = post(&app, "/api/v1/password-reset", ask(i)).await;
            assert_eq!(status, StatusCode::ACCEPTED, "request {i}");
        }
        // Sign-up shares the allowance, and nothing more is mailed or made.
        let (status, _, _) = post(
            &app,
            "/api/v1/register",
            serde_json::json!({ "email": NEW, "password": PASSWORD }),
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(s.mailer.sent().len(), 0);
        s.advance(Duration::hours(1));
        let (status, _, _) = post(&app, "/api/v1/password-reset", ask(11)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn without_mail_sign_up_and_reset_are_closed() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub_with(&now) else { return };
        let app = ck_hub::router(Arc::new(hub));
        let (status, _, _) = post(
            &app,
            "/api/v1/register",
            serde_json::json!({ "email": NEW, "password": PASSWORD }),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        let (status, _, _) = post(
            &app,
            "/api/v1/password-reset",
            serde_json::json!({ "email": NEW }),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }
}
