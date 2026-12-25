//! Accounts: logging in, sessions, organizations and roles.
//!
//! Sticks do not use this. They sign their messages with their own secret.

use std::collections::HashMap;
use std::sync::Mutex;

use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};
use time::{Duration, OffsetDateTime};

use crate::hub::Hub;
use crate::limiter::Limiter;
use crate::lock::Locked;
use crate::store::{Membership, NewUser, Organization, Role, Store, StoreError, User};
use crate::totp::TotpError;

/// A session ends this long after the login, used or not.
pub const SESSION_LIFETIME_HOURS: i64 = 12;
/// Wrong passwords one source may try for one email before that source is locked out of it for
/// [`NAME_LOCKOUT_SECONDS`]. Per source, so a stranger cannot lock an organizer out of a contest.
pub const MAX_FAILED_LOGINS: u32 = 5;
/// Wrong passwords for one email from all sources together, against guessing from many addresses.
pub const MAX_FAILED_LOGINS_ALL_SOURCES: u32 = 100;
pub const NAME_LOCKOUT_SECONDS: i64 = 300;
pub const MIN_PASSWORD_LENGTH: usize = 12;
pub const MAX_EMAIL_LENGTH: usize = 254;
/// Mails sent to one address in [`MAIL_WINDOW_SECONDS`], and to all addresses in
/// [`MAIL_ALL_WINDOW_SECONDS`]. Over the limit nothing is sent, and nothing says so.
pub const MAX_MAILS_PER_ADDRESS: u32 = 3;
pub const MAIL_WINDOW_SECONDS: i64 = 300;
pub const MAX_MAILS_ALL: u32 = 120;
pub const MAIL_ALL_WINDOW_SECONDS: i64 = 60;
/// Mails sent to all addresses in a day. Each one is paid for, and the per-minute limit alone allows
/// 170 000 a day. Counted in memory, so a restart starts the day again.
pub const MAX_MAILS_PER_DAY: u32 = 500;
/// Mail made by a stranger's sign-up stops once this many mails have gone in the day, so the rest
/// of [`MAX_MAILS_PER_DAY`] is kept for password resets and invitations. Anyone can send a sign-up,
/// and a flood of them must not use up the mail those need. One daily count serves both limits, so
/// they cannot drift apart.
pub const MAX_SIGNUP_MAILS_PER_DAY: u32 = 300;
const MAIL_DAY_SECONDS: i64 = 24 * 3600;

/// How much work hashing a password takes. The default is the minimum OWASP recommends for
/// Argon2id; a slower machine can afford more.
#[derive(Debug, Clone, Copy)]
pub struct PasswordCost {
    pub memory_kib: u32,
    pub passes: u32,
}

impl Default for PasswordCost {
    fn default() -> Self {
        Self {
            memory_kib: 19 * 1024,
            passes: 2,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum LoginError {
    /// The same answer for an unknown name and a wrong password.
    BadCredentials,
    /// The password was right but the email was never confirmed. Said only after the password
    /// matched, so a guesser learns nothing from it.
    NotVerified,
    /// Confirmed, but nobody invited it and no administrator approved it. Also said only after
    /// the password matched.
    Pending,
    TooManyAttempts,
    /// The password was right and the account has two-factor on, but no code came with it. Said
    /// only after the password matched.
    TotpRequired,
    /// The code was wrong, old or used before.
    WrongCode,
    Unavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AccessError {
    /// No session, or one that ended.
    Unauthorized,
    /// No such organization, or the user is not a member. The two look the same.
    NotFound,
    /// A member whose role is not allowed to do this.
    Forbidden,
    /// No organization was named and the user belongs to several.
    Ambiguous,
    Unavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CreateUserError {
    BadEmail,
    PasswordTooShort,
    EmailTaken,
    Unavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub enum OrganizationError {
    BadSlug,
    SlugTaken,
    NoSuchOrganization,
    NoSuchUser,
    AlreadyMember,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub email: String,
    /// Platform staff may make organizations. It gives no access to any organization's data.
    pub staff: bool,
}

/// Who is asking, in which organization, and with what role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub account: Account,
    pub organization: Organization,
    pub role: Role,
}

/// What the Hub keeps for accounts besides the database.
pub struct Accounts {
    pub(crate) cost: PasswordCost,
    /// A hash nobody can match, checked when the name is unknown so that an unknown name takes as
    /// long to refuse as a wrong password.
    dummy_hash: String,
    /// Failed logins, mail and every other count of events in a window.
    pub(crate) limiter: Limiter,
    /// The newest authenticator step accepted for each account, so a code works once.
    /// shortcut: kept in memory, which is right while the Hub runs one replica (ck-infra sets
    /// `max_replicas = 1`); keep it in the store before there are two.
    pub(crate) totp_steps: Mutex<HashMap<String, u64>>,
    /// Codes the forge may trade for a session, see `forge.rs`.
    pub(crate) forge_codes: Mutex<crate::forge::OpenCodes>,
    /// Pairing codes waiting for an answer in the browser, see `forge.rs`.
    pub(crate) forge_pairings: Mutex<crate::forge::OpenPairings>,
    /// Organizations found by slug. No code renames or deletes one, so an entry never goes stale
    /// (only hits are kept: an organization made later is found); one entry per organization.
    orgs: Mutex<HashMap<String, Organization>>,
}

impl Accounts {
    pub(crate) fn new(cost: PasswordCost) -> Self {
        Self {
            cost,
            dummy_hash: hash(cost, "a password nobody uses").expect("the dummy hash"),
            limiter: Limiter::new(),
            totp_steps: Mutex::new(HashMap::new()),
            forge_codes: Mutex::new(HashMap::new()),
            forge_pairings: Mutex::new(HashMap::new()),
            orgs: Mutex::new(HashMap::new()),
        }
    }

    /// Forgets the failed logins of an account, from every source.
    pub(crate) fn clear_failed_logins(&self, email: &str) {
        let all = login_key(email);
        self.limiter.clear(&all);
        self.limiter.clear_starting(&format!("{all}\n"));
    }

    /// Whether one more mail may go to `email`. Counts the mail when it may.
    pub(crate) fn mail_allowed(&self, email: &str, now: OffsetDateTime) -> bool {
        self.take_mail(email, now, MAX_MAILS_PER_DAY)
    }

    /// [`mail_allowed`](Self::mail_allowed) for mail that a stranger's sign-up makes the Hub send:
    /// refused once [`MAX_SIGNUP_MAILS_PER_DAY`] mails have gone in the day.
    pub(crate) fn signup_mail_allowed(&self, email: &str, now: OffsetDateTime) -> bool {
        self.take_mail(email, now, MAX_SIGNUP_MAILS_PER_DAY)
    }

    fn take_mail(&self, email: &str, now: OffsetDateTime, day_max: u32) -> bool {
        let address = format!("mail:{}", email.to_lowercase());
        let day = ("mail:day", day_max, MAIL_DAY_SECONDS);
        let limits = [
            (address.as_str(), MAX_MAILS_PER_ADDRESS, MAIL_WINDOW_SECONDS),
            ("mail:*", MAX_MAILS_ALL, MAIL_ALL_WINDOW_SECONDS),
            day,
        ];
        if !self.limiter.take_all(&limits, now) {
            return false;
        }
        // Said once, as the last mail goes: the refusals after it are silent on purpose.
        if self
            .limiter
            .blocked(day.0, now, MAX_MAILS_PER_DAY, MAIL_DAY_SECONDS)
        {
            tracing::error!("the daily mail limit is used up: no more mail is sent for a day");
        }
        true
    }
}

/// The counter of failed logins of one email from all sources; the counter of one source adds a
/// line break and the source, which no account's email can hold. Prefixed so that no text typed as an email can name
/// another counter, such as the daily mail count or the limit of a source.
pub(crate) fn login_key(email: &str) -> String {
    format!("login:{}", email.to_lowercase())
}

pub(crate) fn hash(cost: PasswordCost, password: &str) -> Result<String, String> {
    let params = Params::new(cost.memory_kib, cost.passes, 1, None).map_err(|e| e.to_string())?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|e| e.to_string())
}

pub(crate) fn token_hash(token: &str) -> String {
    ck_crypto::sha256_hex(token.as_bytes())
}

pub(crate) fn unavailable(error: &StoreError) {
    tracing::error!("{error}");
}

impl Hub {
    pub fn create_user(&self, email: &str, password: &str) -> Result<User, CreateUserError> {
        create_user(
            self.store.as_ref(),
            self.accounts.cost,
            (self.clock)(),
            email,
            password,
        )
    }

    pub fn create_organization(
        &self,
        slug: &str,
        name: &str,
        owner_email: &str,
    ) -> Result<Organization, OrganizationError> {
        create_organization_using(self.store.as_ref(), slug, name, owner_email, || {
            self.insert_organization(slug, name)
        })
    }

    pub fn add_member(&self, slug: &str, email: &str, role: Role) -> Result<(), OrganizationError> {
        add_member(self.store.as_ref(), slug, email, role)
    }

    /// Checks an email and password. On success returns the session token for the browser's cookie.
    pub fn login(&self, email: &str, password: &str) -> Result<(String, Account), LoginError> {
        self.login_with_code(email, password, None)
    }

    /// [`login`](Self::login) for an account that may have two-factor on: `code` is the one from
    /// its authenticator app.
    pub fn login_with_code(
        &self,
        email: &str,
        password: &str,
        code: Option<&str>,
    ) -> Result<(String, Account), LoginError> {
        self.login_from("", email, password, code)
    }

    /// [`login_with_code`](Self::login_with_code) from the network address `source`.
    pub(crate) fn login_from(
        &self,
        source: &str,
        email: &str,
        password: &str,
        code: Option<&str>,
    ) -> Result<(String, Account), LoginError> {
        let now = (self.clock)();
        // No account has a longer email, so such a text is not remembered by name: it must not
        // make the Hub keep keys of arbitrary size that a stranger sends.
        let keys = (email.chars().count() <= MAX_EMAIL_LENGTH).then(|| {
            let all = login_key(email);
            [
                (format!("{all}\n{source}"), MAX_FAILED_LOGINS),
                (all, MAX_FAILED_LOGINS_ALL_SOURCES),
            ]
        });
        let accounts = &self.accounts;
        // A locked email is refused before any hashing is done; each email has its own bounded
        // counters so guesses on other names cannot lock out unrelated accounts.
        if keys.iter().flatten().any(|(key, max)| {
            accounts
                .limiter
                .blocked(key, now, *max, NAME_LOCKOUT_SECONDS)
        }) {
            return Err(LoginError::TooManyAttempts);
        }

        let user = self.store.user_by_email(email).map_err(|error| {
            unavailable(&error);
            LoginError::Unavailable
        })?;
        let hash = user
            .as_ref()
            .map_or(accounts.dummy_hash.as_str(), |u| u.password_hash.as_str());
        let matches = Argon2::default()
            .verify_password(password.as_bytes(), hash)
            .is_ok();
        let Some(user) = user.filter(|_| matches) else {
            for (key, _) in keys.iter().flatten() {
                accounts.limiter.count(key, now, NAME_LOCKOUT_SECONDS);
            }
            return Err(LoginError::BadCredentials);
        };
        // Only this source's failures: the right password must not hand the others new guesses.
        if let Some([(key, _), _]) = &keys {
            accounts.limiter.clear(key);
        }
        if user.email_verified_at.is_none() {
            return Err(LoginError::NotVerified);
        }
        // An account nobody asked for stays out until an administrator lets it in. An invitation,
        // or a membership someone already gave it, counts as being asked for.
        if user.pending && !user.is_platform_staff {
            let failed = |error: StoreError| {
                unavailable(&error);
                LoginError::Unavailable
            };
            let wanted = !self
                .store
                .open_invitations_for(&user.email, now)
                .map_err(failed)?
                .is_empty()
                || !self.store.memberships(&user.id).map_err(failed)?.is_empty();
            if !wanted {
                return Err(LoginError::Pending);
            }
            self.store.approve_user(&user.id).map_err(failed)?;
        }

        // A stolen password alone must not open an account that has two-factor on. The code has
        // its own attempt limit, which a right password does not reset.
        if user.totp.is_some() {
            let Some(code) = code else {
                return Err(LoginError::TotpRequired);
            };
            self.check_totp(&user, code).map_err(|error| match error {
                TotpError::WrongCode => LoginError::WrongCode,
                TotpError::TooManyAttempts => LoginError::TooManyAttempts,
                _ => LoginError::Unavailable,
            })?;
        }

        // Expired sessions are only ever deleted here, so the table does not grow for ever.
        self.store.delete_expired_sessions(now).map_err(|error| {
            unavailable(&error);
            LoginError::Unavailable
        })?;
        let token = ck_crypto::generate_stick_token();
        let token = token.expose().to_owned();
        self.store
            .create_session(
                &token_hash(&token),
                &user.id,
                now + Duration::hours(SESSION_LIFETIME_HOURS),
            )
            .map_err(|error| {
                unavailable(&error);
                LoginError::Unavailable
            })?;
        Ok((
            token,
            Account {
                id: user.id,
                email: user.email,
                staff: user.is_platform_staff,
            },
        ))
    }

    /// The account a session token belongs to.
    pub fn account(&self, token: &str) -> Result<Account, AccessError> {
        let hash = token_hash(token);
        let store_failed = |error: StoreError| {
            unavailable(&error);
            AccessError::Unavailable
        };
        let (user_id, ends) = self
            .store
            .session(&hash)
            .map_err(store_failed)?
            .ok_or(AccessError::Unauthorized)?;
        if ends <= (self.clock)() {
            self.store.delete_session(&hash).map_err(store_failed)?;
            return Err(AccessError::Unauthorized);
        }
        let user = self
            .store
            .user(&user_id)
            .map_err(store_failed)?
            .ok_or(AccessError::Unauthorized)?;
        Ok(Account {
            id: user.id,
            email: user.email,
            staff: user.is_platform_staff,
        })
    }

    /// The organizations the account belongs to.
    pub fn organizations_of(&self, account: &Account) -> Result<Vec<Membership>, AccessError> {
        self.store.memberships(&account.id).map_err(|error| {
            unavailable(&error);
            AccessError::Unavailable
        })
    }

    /// The account, if it is a member of the organization with this slug and its role may do what
    /// `needed` asks for.
    pub fn access(&self, token: &str, slug: &str, needed: Role) -> Result<Access, AccessError> {
        let account = self.account(token)?;
        let store_failed = |error: StoreError| {
            unavailable(&error);
            AccessError::Unavailable
        };
        let cached = self.accounts.orgs.locked().get(slug).cloned();
        let organization = if let Some(found) = cached {
            found
        } else {
            let found = self
                .store
                .organization_by_slug(slug)
                .map_err(store_failed)?
                .ok_or(AccessError::NotFound)?;
            self.accounts
                .orgs
                .locked()
                .insert(slug.to_owned(), found.clone());
            found
        };
        // The role is read now, so a changed role applies to a session that is already open.
        let role = self
            .store
            .membership(&organization.id, &account.id)
            .map_err(store_failed)?
            .ok_or(AccessError::NotFound)?;
        if !role.allows(needed) {
            return Err(AccessError::Forbidden);
        }
        Ok(Access {
            account,
            organization,
            role,
        })
    }

    /// For the routes without an organization in the address: the one the account belongs to.
    pub fn access_sole(&self, token: &str, needed: Role) -> Result<Access, AccessError> {
        let account = self.account(token)?;
        let mut memberships = self.organizations_of(&account)?;
        let membership = match memberships.len() {
            0 => return Err(AccessError::NotFound),
            1 => memberships.remove(0),
            _ => return Err(AccessError::Ambiguous),
        };
        if !membership.role.allows(needed) {
            return Err(AccessError::Forbidden);
        }
        Ok(Access {
            account,
            organization: membership.organization,
            role: membership.role,
        })
    }

    /// Ends a session. A token that is not a session is ignored.
    pub fn logout(&self, token: &str) {
        if let Err(error) = self.store.delete_session(&token_hash(token)) {
            unavailable(&error);
        }
    }
}

pub(crate) fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    email.chars().count() <= MAX_EMAIL_LENGTH
        && !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && !email.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub(crate) fn valid_slug(slug: &str) -> bool {
    (1..=63).contains(&slug.len())
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !slug.starts_with('-')
        && !slug.ends_with('-')
}

/// Adds an account to `store`: checks the email and the password, and keeps only a hash of the
/// password. `ck-hub create-user` uses this without starting a Hub.
pub fn create_user(
    store: &dyn Store,
    cost: PasswordCost,
    now: OffsetDateTime,
    email: &str,
    password: &str,
) -> Result<User, CreateUserError> {
    if !valid_email(email) {
        return Err(CreateUserError::BadEmail);
    }
    if password.chars().count() < MIN_PASSWORD_LENGTH {
        return Err(CreateUserError::PasswordTooShort);
    }
    let password_hash = hash(cost, password).map_err(|error| {
        tracing::error!("cannot hash a password: {error}");
        CreateUserError::Unavailable
    })?;
    let created = store
        .create_user(NewUser {
            email: email.to_owned(),
            password_hash,
            email_verified_at: Some(now),
            created_at: now,
            // Made by whoever runs the Hub.
            pending: false,
        })
        .map_err(|error| {
            unavailable(&error);
            CreateUserError::Unavailable
        })?;
    created.ok_or(CreateUserError::EmailTaken)
}

/// Makes an organization whose first owner is the account with `owner_email`.
pub fn create_organization(
    store: &dyn Store,
    slug: &str,
    name: &str,
    owner_email: &str,
) -> Result<Organization, OrganizationError> {
    create_organization_using(store, slug, name, owner_email, || {
        store.create_organization(slug, name)
    })
}

fn create_organization_using(
    store: &dyn Store,
    slug: &str,
    name: &str,
    owner_email: &str,
    insert: impl FnOnce() -> Result<Option<Organization>, StoreError>,
) -> Result<Organization, OrganizationError> {
    let store_failed = |error: StoreError| {
        unavailable(&error);
        OrganizationError::Unavailable
    };
    if !valid_slug(slug) || name.trim().is_empty() || name.chars().any(char::is_control) {
        return Err(OrganizationError::BadSlug);
    }
    let owner = store
        .user_by_email(owner_email)
        .map_err(store_failed)?
        .ok_or(OrganizationError::NoSuchUser)?;
    let organization = insert()
        .map_err(store_failed)?
        .ok_or(OrganizationError::SlugTaken)?;
    store
        .add_member(&organization.id, &owner.id, Role::Owner)
        .map_err(store_failed)?;
    Ok(organization)
}

/// Makes the account with `email` a member of the organization with this slug.
pub fn add_member(
    store: &dyn Store,
    slug: &str,
    email: &str,
    role: Role,
) -> Result<(), OrganizationError> {
    let store_failed = |error: StoreError| {
        unavailable(&error);
        OrganizationError::Unavailable
    };
    let organization = store
        .organization_by_slug(slug)
        .map_err(store_failed)?
        .ok_or(OrganizationError::NoSuchOrganization)?;
    let user = store
        .user_by_email(email)
        .map_err(store_failed)?
        .ok_or(OrganizationError::NoSuchUser)?;
    if store
        .add_member(&organization.id, &user.id, role)
        .map_err(store_failed)?
    {
        Ok(())
    } else {
        Err(OrganizationError::AlreadyMember)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::limiter::{Counted, MAX_COUNTERS, SHARED_ALLOWANCES};
    use crate::lock::Locked;
    use crate::registry::Registry;

    fn hub(now: Arc<Mutex<OffsetDateTime>>) -> Option<Hub> {
        let store = Arc::new(crate::cosmos_fixture::TestCosmos::new()?);
        let clock = Box::new(move || *now.locked());
        Some(
            Hub::new(Registry::empty(), store, None, clock).with_password_cost(PasswordCost {
                memory_kib: 8,
                passes: 1,
            }),
        )
    }

    fn remembered(hub: &Hub) -> usize {
        hub.accounts.limiter.counts.locked().len()
    }

    #[test]
    fn an_organization_found_by_slug_is_kept_and_an_unknown_one_is_not() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(now) else { return };
        hub.create_user("ana@example.org", "correct horse battery")
            .expect("user");
        hub.create_organization("acme", "Acme", "ana@example.org")
            .expect("organization");
        let (token, _) = hub
            .login("ana@example.org", "correct horse battery")
            .expect("login");
        assert!(hub.access(&token, "acme", Role::Viewer).is_ok());
        assert!(hub.accounts.orgs.locked().contains_key("acme"));
        assert!(hub.access(&token, "acme", Role::Viewer).is_ok());
        assert!(matches!(
            hub.access(&token, "nobody", Role::Viewer),
            Err(AccessError::NotFound)
        ));
        assert!(!hub.accounts.orgs.locked().contains_key("nobody"));
    }

    #[test]
    fn an_older_request_does_not_make_the_sweep_run_again() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };
        let accounts = &hub.accounts;
        let start = *now.locked();
        let mut failures = accounts.limiter.counts.locked();
        let stale = || Counted {
            count: 1,
            since: start - Duration::seconds(1000),
            window: 1,
        };
        // Times 100, 101, 100, 101 (seconds from start): only the first two may scan.
        accounts.limiter.sweep(&mut failures, start);
        accounts
            .limiter
            .sweep(&mut failures, start + Duration::seconds(1));
        failures.insert("stale".to_owned(), stale());
        accounts.limiter.sweep(&mut failures, start);
        accounts
            .limiter
            .sweep(&mut failures, start + Duration::seconds(1));
        assert!(
            failures.contains_key("stale"),
            "no second scan in the same second"
        );
        accounts
            .limiter
            .sweep(&mut failures, start + Duration::seconds(2));
        assert!(
            !failures.contains_key("stale"),
            "the next second still cleans up"
        );
    }

    #[test]
    fn a_long_count_survives_the_end_of_a_shorter_one() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };
        let accounts = &hub.accounts;
        let start = *now.locked();

        for _ in 0..2 {
            accounts.limiter.count("long", start, 600);
        }
        // A count with a window shorter than the long one starts after the shorter lockout time.
        let later = start + Duration::seconds(NAME_LOCKOUT_SECONDS + 1);
        accounts.limiter.count("short", later, 60);
        assert_eq!(
            accounts.limiter.counts.locked()["long"].count,
            2,
            "the long count is kept for its whole window"
        );
    }

    #[test]
    fn a_login_name_cannot_touch_another_counter() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };
        for i in 0..MAX_MAILS_PER_DAY {
            let at = *now.locked();
            assert!(hub.accounts.mail_allowed(&format!("p{i}@example.org"), at));
            *now.locked() += Duration::seconds(1);
        }
        *now.locked() += Duration::seconds(NAME_LOCKOUT_SECONDS);
        assert!(hub.login("mail:day", "wrong").is_err());
        let at = *now.locked();
        assert!(!hub.accounts.mail_allowed("late@example.org", at));
    }

    #[test]
    fn a_flood_of_new_sources_stops_growing_the_counters() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };
        let at = *now.locked();
        for i in 0..MAX_COUNTERS {
            assert!(hub.accounts.limiter.take(&format!("src-x:{i}"), at, 1, 60));
        }
        // New sources are not remembered and share one allowance; a known one keeps its own.
        for i in 0..SHARED_ALLOWANCES {
            assert!(
                hub.accounts
                    .limiter
                    .take(&format!("src-x:new{i}"), at, 1, 60)
            );
        }
        assert!(!hub.accounts.limiter.take("src-x:more", at, 1, 60));
        assert!(hub.accounts.limiter.take("src-y:more", at, 1, 60));
        assert_eq!(remembered(&hub), MAX_COUNTERS + 2);
        assert!(!hub.accounts.limiter.take("src-x:0", at, 1, 60));
        // Global caps and failures are counted all the same.
        assert!(hub.accounts.limiter.take("pair-start:*", at, 1, 60));
        assert!(!hub.accounts.limiter.take("pair-start:*", at, 1, 60));
        hub.accounts.limiter.count("failure", at, 60);
        assert_eq!(remembered(&hub), MAX_COUNTERS + 4);
        let later = at + Duration::seconds(61);
        assert!(hub.accounts.limiter.take("src-x:new", later, 1, 60));
        assert_eq!(remembered(&hub), 1);
    }

    #[test]
    fn old_counts_are_looked_for_once_a_second() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };
        let at = *now.locked();
        hub.accounts.limiter.count("first", at, 60);
        // Over at once, but the map was already looked through in this second.
        hub.accounts.limiter.count("gone", at, 0);
        hub.accounts.limiter.count("second", at, 60);
        assert_eq!(remembered(&hub), 3);
        hub.accounts
            .limiter
            .count("third", at + Duration::seconds(1), 60);
        assert_eq!(remembered(&hub), 3);
    }

    #[test]
    fn a_day_of_mail_has_a_ceiling() {
        let start = OffsetDateTime::now_utc();
        let Some(hub) = hub(Arc::new(Mutex::new(start))) else {
            return;
        };
        // A hundred a minute stays under the limit per minute.
        let at = |i: u32| start + Duration::seconds(i64::from(i / 100) * 61);
        for i in 0..MAX_MAILS_PER_DAY - 1 {
            assert!(
                hub.accounts
                    .mail_allowed(&format!("p{i}@example.org"), at(i))
            );
        }
        let later = at(MAX_MAILS_PER_DAY) + Duration::seconds(61);
        // Many ask for the last mail of the day at once; one gets it.
        let taken = std::thread::scope(|scope| {
            let asking: Vec<_> = (0..16)
                .map(|i| {
                    let hub = &hub;
                    scope.spawn(move || {
                        hub.accounts
                            .mail_allowed(&format!("last{i}@example.org"), later)
                    })
                })
                .collect();
            asking
                .into_iter()
                .map(|one| one.join().expect("a thread"))
                .filter(|&allowed| allowed)
                .count()
        });
        assert_eq!(taken, 1);
        assert!(!hub.accounts.mail_allowed("late@example.org", later));
        let next_day = start + Duration::seconds(MAIL_DAY_SECONDS);
        assert!(hub.accounts.mail_allowed("late@example.org", next_day));
    }

    #[test]
    fn a_flood_of_sign_ups_leaves_mail_for_resets_and_invitations() {
        let start = OffsetDateTime::now_utc();
        let Some(hub) = hub(Arc::new(Mutex::new(start))) else {
            return;
        };
        let accounts = &hub.accounts;
        // A hundred a minute stays under the limit per minute.
        let at = |base: OffsetDateTime, i: u32| base + Duration::seconds(i64::from(i / 100) * 61);
        // The day starts with one mail that is not a sign-up, an hour before the flood.
        assert!(accounts.mail_allowed("first@example.org", start));
        let flood = start + Duration::hours(1);
        for i in 0..MAX_SIGNUP_MAILS_PER_DAY - 1 {
            assert!(accounts.signup_mail_allowed(&format!("s{i}@example.org"), at(flood, i)));
        }
        let later = at(flood, MAX_SIGNUP_MAILS_PER_DAY) + Duration::seconds(61);
        assert!(!accounts.signup_mail_allowed("one-more@example.org", later));
        // The rest of the day is still there for everything else, up to the day's total.
        for i in 0..MAX_MAILS_PER_DAY - MAX_SIGNUP_MAILS_PER_DAY {
            let when = later + Duration::seconds(i64::from(i / 100) * 61);
            assert!(accounts.mail_allowed(&format!("r{i}@example.org"), when));
        }
        let end = later + Duration::seconds(3 * 61);
        assert!(!accounts.mail_allowed("late@example.org", end));
        // The next day the flood again cannot take more than its share.
        let next_day = start + Duration::seconds(MAIL_DAY_SECONDS) + Duration::minutes(1);
        for i in 0..MAX_SIGNUP_MAILS_PER_DAY {
            assert!(accounts.signup_mail_allowed(&format!("n{i}@example.org"), at(next_day, i)));
        }
        let after = at(next_day, MAX_SIGNUP_MAILS_PER_DAY) + Duration::seconds(61);
        assert!(!accounts.signup_mail_allowed("one-more-n@example.org", after));
        assert!(accounts.mail_allowed("reset@example.org", after));
    }

    #[test]
    fn counting_stops_at_the_limit_in_one_step() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };
        let at = *now.locked();
        let allowed = (0..5)
            .filter(|_| hub.accounts.limiter.take("k", at, 3, 60))
            .count();
        assert_eq!(allowed, 3);
    }

    #[test]
    fn wrong_logins_cannot_fill_the_memory_of_the_hub() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };

        // A name no account can have is refused like any other, but not remembered by name.
        let huge = "x".repeat(60_000);
        assert_eq!(
            hub.login(&huge, "whatever").err(),
            Some(LoginError::BadCredentials)
        );
        assert_eq!(remembered(&hub), 0, "oversized login names are not tracked");

        for name in ["a", "b", "c"] {
            assert!(hub.login(name, "whatever").is_err());
        }
        assert_eq!(remembered(&hub), 6, "one count for the source, one for all");

        // Once their lockout time has passed, old failures are forgotten at the next one.
        *now.locked() += Duration::seconds(NAME_LOCKOUT_SECONDS);
        assert!(hub.login("d", "whatever").is_err());
        assert_eq!(
            remembered(&hub),
            2,
            "expired names are swept, leaving only the new name"
        );
    }

    #[test]
    fn failed_logins_on_many_names_do_not_lock_other_accounts_or_overflow_memory() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };
        hub.create_user("ana@example.org", "correct horse battery")
            .expect("ana");

        let at = *now.locked();
        for i in 0..=MAX_COUNTERS + 25 {
            hub.accounts.limiter.count(
                &format!("login:fake{i}@example.org"),
                at,
                NAME_LOCKOUT_SECONDS,
            );
        }
        assert!(
            remembered(&hub) <= MAX_COUNTERS + 64,
            "failure counters stay bounded: MAX_COUNTERS plus the shared overflow buckets"
        );
        assert!(
            hub.login("ana@example.org", "correct horse battery")
                .is_ok(),
            "guessing many other names must not lock out an unrelated account"
        );
    }

    #[test]
    fn one_source_guessing_does_not_lock_the_others_out_of_an_account() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };
        let (email, password) = ("ana@example.org", "correct horse battery");
        hub.create_user(email, password).expect("ana");
        for _ in 0..MAX_FAILED_LOGINS {
            let _ = hub.login_from("203.0.113.9", email, "wrong", None);
        }
        assert_eq!(
            hub.login_from("203.0.113.9", email, password, None).err(),
            Some(LoginError::TooManyAttempts)
        );
        assert!(
            hub.login_from("198.51.100.7", email, password, None)
                .is_ok()
        );

        // Guessing from many addresses is still stopped, a success in between does not help it.
        for i in 0..MAX_FAILED_LOGINS_ALL_SOURCES {
            let _ = hub.login_from(&format!("bot-{i}"), email, "wrong", None);
        }
        assert_eq!(
            hub.login_from("198.51.100.7", email, password, None).err(),
            Some(LoginError::TooManyAttempts)
        );
        hub.accounts.clear_failed_logins(email);
        assert!(hub.login_from("203.0.113.9", email, password, None).is_ok());
    }

    fn fill_counters(hub: &Hub, at: OffsetDateTime) {
        for i in 0..MAX_COUNTERS {
            hub.accounts
                .limiter
                .count(&format!("src-x:{i}"), at, NAME_LOCKOUT_SECONDS);
        }
    }

    #[test]
    fn a_name_the_full_map_does_not_hold_is_still_locked_after_too_many_failures() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };
        let at = *now.locked();
        fill_counters(&hub, at);
        for _ in 0..MAX_FAILED_LOGINS {
            assert!(matches!(
                hub.login("new@example.org", "wrong"),
                Err(LoginError::BadCredentials)
            ));
        }
        assert!(matches!(
            hub.login("new@example.org", "wrong"),
            Err(LoginError::TooManyAttempts)
        ));
    }

    #[test]
    fn a_name_locked_through_the_overflow_bucket_stays_locked_when_the_map_shrinks() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };
        let at = *now.locked();
        fill_counters(&hub, at);
        for _ in 0..MAX_FAILED_LOGINS {
            let _ = hub.login("new@example.org", "wrong");
        }
        // The filler counters expire (a shorter window than the lockout), so the map is below the cap again.
        hub.accounts
            .limiter
            .counts
            .locked()
            .retain(|key, _| !key.starts_with("src-x:"));
        assert!(remembered(&hub) < MAX_COUNTERS);
        assert!(matches!(
            hub.login("new@example.org", "wrong"),
            Err(LoginError::TooManyAttempts)
        ));
    }

    #[test]
    fn a_login_name_ending_in_a_star_is_counted_under_the_same_cap() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let Some(hub) = hub(Arc::clone(&now)) else {
            return;
        };
        let at = *now.locked();
        fill_counters(&hub, at);
        for i in 0..200 {
            let _ = hub.login(&format!("p{i}@example.org:*"), "wrong");
        }
        assert!(
            remembered(&hub) <= MAX_COUNTERS + 64,
            "names ending in :* grew the map past its cap"
        );
    }
}
