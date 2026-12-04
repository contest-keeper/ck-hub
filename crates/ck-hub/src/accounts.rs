//! Accounts: logging in, sessions, organizations and roles.
//!
//! Sticks do not use this. They sign their messages with their own secret.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};
use time::{Duration, OffsetDateTime};

use crate::hub::Hub;
use crate::store::{Membership, NewUser, Organization, Role, Store, StoreError, User};

/// A session ends this long after the login, used or not.
pub const SESSION_LIFETIME_HOURS: i64 = 12;
/// Wrong passwords tried for one email before it is locked for [`NAME_LOCKOUT_SECONDS`].
pub const MAX_FAILED_LOGINS: u32 = 5;
pub const NAME_LOCKOUT_SECONDS: i64 = 300;
/// Wrong passwords tried for any names in [`ALL_LOCKOUT_SECONDS`], which stops guessing across
/// many names at once.
pub const MAX_FAILED_LOGINS_ALL: u32 = 60;
pub const ALL_LOCKOUT_SECONDS: i64 = 60;
pub const MIN_PASSWORD_LENGTH: usize = 12;
pub const MAX_EMAIL_LENGTH: usize = 254;
/// Keys held at once before a new source is no longer remembered; far above what real use makes.
const MAX_COUNTERS: usize = 20_000;
/// How many times the allowance of one source all sources that are not remembered share.
const SHARED_ALLOWANCES: u32 = 10;
/// Mails sent to one address in [`MAIL_WINDOW_SECONDS`], and to all addresses in
/// [`MAIL_ALL_WINDOW_SECONDS`]. Over the limit nothing is sent, and nothing says so.
pub const MAX_MAILS_PER_ADDRESS: u32 = 3;
pub const MAIL_WINDOW_SECONDS: i64 = 300;
pub const MAX_MAILS_ALL: u32 = 120;
pub const MAIL_ALL_WINDOW_SECONDS: i64 = 60;
/// Mails sent to all addresses in a day. Each one is paid for, and the per-minute limit alone allows
/// 170 000 a day. Counted in memory, so a restart starts the day again.
pub const MAX_MAILS_PER_DAY: u32 = 500;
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

struct Failures {
    count: u32,
    since: OffsetDateTime,
    /// How long this count lasts; counters with different windows share the map.
    window: i64,
}

/// What the Hub keeps for accounts besides the database.
pub struct Accounts {
    pub(crate) cost: PasswordCost,
    /// A hash nobody can match, checked when the name is unknown so that an unknown name takes as
    /// long to refuse as a wrong password.
    dummy_hash: String,
    failures: Mutex<HashMap<String, Failures>>,
    /// The second in which the old counts were last dropped.
    swept: AtomicI64,
    /// Codes the forge may trade for a session, see `forge.rs`.
    pub(crate) forge_codes: Mutex<crate::forge::OpenCodes>,
    /// Pairing codes waiting for an answer in the browser, see `forge.rs`.
    pub(crate) forge_pairings: Mutex<crate::forge::OpenPairings>,
}

impl Accounts {
    pub(crate) fn new(cost: PasswordCost) -> Self {
        Self {
            cost,
            dummy_hash: hash(cost, "a password nobody uses").expect("the dummy hash"),
            failures: Mutex::new(HashMap::new()),
            swept: AtomicI64::new(i64::MIN),
            forge_codes: Mutex::new(HashMap::new()),
            forge_pairings: Mutex::new(HashMap::new()),
        }
    }

    fn blocked(&self, key: &str, now: OffsetDateTime, max: u32, window: i64) -> bool {
        let failures = self.failures.lock().expect("failures lock");
        Self::over(&failures, key, now, max, window)
    }

    fn over(
        failures: &HashMap<String, Failures>,
        key: &str,
        now: OffsetDateTime,
        max: u32,
        window: i64,
    ) -> bool {
        failures
            .get(key)
            .is_some_and(|f| f.count >= max && now < f.since + Duration::seconds(window))
    }

    fn fail(&self, key: &str, now: OffsetDateTime, window: i64) {
        self.record(
            &mut self.failures.lock().expect("failures lock"),
            key,
            now,
            window,
        );
    }

    /// Drops the counts whose window is over, which keeps the map from growing for ever. Each is
    /// kept for its own window: a shorter-lived count must not cut a longer one (pairing tries last
    /// 600 s). At most once a second: the scan holds the lock that logins and mail wait for, and a
    /// flood of requests must not make it run for each of them.
    fn sweep(&self, failures: &mut HashMap<String, Failures>, now: OffsetDateTime) {
        let second = now.unix_timestamp();
        // fetch_max: a request that captured its time earlier must not move the marker back.
        if self.swept.fetch_max(second, Ordering::Relaxed) < second {
            failures.retain(|_, f| now < f.since + Duration::seconds(f.window));
        }
    }

    fn record(
        &self,
        failures: &mut HashMap<String, Failures>,
        key: &str,
        now: OffsetDateTime,
        window: i64,
    ) {
        self.sweep(failures, now);
        let entry = failures.entry(key.to_owned()).or_insert(Failures {
            count: 0,
            since: now,
            window,
        });
        // A new window starts when the old one is over.
        if now >= entry.since + Duration::seconds(window) {
            *entry = Failures {
                count: 0,
                since: now,
                window,
            };
        }
        entry.count += 1;
    }

    pub(crate) fn clear(&self, key: &str) {
        self.failures.lock().expect("failures lock").remove(key);
    }

    /// Whether `key` is still under `max` counted events in `window` seconds. Does not count.
    pub(crate) fn under_limit(
        &self,
        key: &str,
        now: OffsetDateTime,
        max: u32,
        window: i64,
    ) -> bool {
        !self.blocked(key, now, max, window)
    }

    /// Counts one event for `key` when it is still under `max`, in one step so that parallel
    /// callers cannot all pass the check before any of them counts. False when over the limit.
    pub(crate) fn count_if_under(
        &self,
        key: &str,
        now: OffsetDateTime,
        max: u32,
        window: i64,
    ) -> bool {
        let mut failures = self.failures.lock().expect("failures lock");
        let (mut key, mut max) = (key.to_owned(), max);
        // Stops a flood from many addresses from growing the map, and the sweep of it under the
        // lock, without end. New sources then share one count for each kind of request: still
        // limited, and one kind cannot use up another's. Only source starts: a global cap and a
        // failure keep their own count.
        if key.starts_with("src-") && failures.len() >= MAX_COUNTERS && !failures.contains_key(&key)
        {
            self.sweep(&mut failures, now);
            if failures.len() >= MAX_COUNTERS {
                let kind = key.split(':').next().unwrap_or_default();
                key = format!("full-{kind}");
                max = max.saturating_mul(SHARED_ALLOWANCES);
            }
        }
        if Self::over(&failures, &key, now, max, window) {
            return false;
        }
        self.record(&mut failures, &key, now, window);
        true
    }

    /// Counts one event for `key`.
    pub(crate) fn count(&self, key: &str, now: OffsetDateTime, window: i64) {
        self.fail(key, now, window);
    }

    /// Whether one more mail may go to `email`. Counts the mail when it may.
    pub(crate) fn mail_allowed(&self, email: &str, now: OffsetDateTime) -> bool {
        let address = format!("mail:{}", email.to_lowercase());
        let day = ("mail:day", MAX_MAILS_PER_DAY, MAIL_DAY_SECONDS);
        let limits = [
            (address.as_str(), MAX_MAILS_PER_ADDRESS, MAIL_WINDOW_SECONDS),
            ("mail:*", MAX_MAILS_ALL, MAIL_ALL_WINDOW_SECONDS),
            day,
        ];
        // One lock for the checks and the counts, so parallel callers cannot all take the last mail.
        let mut failures = self.failures.lock().expect("failures lock");
        if limits
            .iter()
            .any(|&(key, max, window)| Self::over(&failures, key, now, max, window))
        {
            return false;
        }
        for (key, _, window) in limits {
            self.record(&mut failures, key, now, window);
        }
        // Said once, as the last mail goes: the refusals after it are silent on purpose.
        if Self::over(&failures, day.0, now, day.1, day.2) {
            tracing::error!("the daily mail limit is used up: no more mail is sent for a day");
        }
        true
    }
}

/// The counter of failed logins of one email. Prefixed so that no text typed as an email can name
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
        create_organization(self.store.as_ref(), slug, name, owner_email)
    }

    pub fn add_member(&self, slug: &str, email: &str, role: Role) -> Result<(), OrganizationError> {
        add_member(self.store.as_ref(), slug, email, role)
    }

    /// Checks an email and password. On success returns the session token for the browser's cookie.
    pub fn login(&self, email: &str, password: &str) -> Result<(String, Account), LoginError> {
        let now = (self.clock)();
        // No account has a longer email, so such a text is only counted with all the others: it
        // must not make the Hub remember text of any size a stranger sends.
        let key = (email.chars().count() <= MAX_EMAIL_LENGTH).then(|| login_key(email));
        let accounts = &self.accounts;
        // A locked email or a flood of guesses is refused before any hashing is done.
        if key
            .as_deref()
            .is_some_and(|key| accounts.blocked(key, now, MAX_FAILED_LOGINS, NAME_LOCKOUT_SECONDS))
            || accounts.blocked("*", now, MAX_FAILED_LOGINS_ALL, ALL_LOCKOUT_SECONDS)
        {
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
            if let Some(key) = &key {
                accounts.fail(key, now, NAME_LOCKOUT_SECONDS);
            }
            accounts.fail("*", now, ALL_LOCKOUT_SECONDS);
            return Err(LoginError::BadCredentials);
        };
        if let Some(key) = &key {
            accounts.clear(key);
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
        let organization = self
            .store
            .organization_by_slug(slug)
            .map_err(store_failed)?
            .ok_or(AccessError::NotFound)?;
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
    let organization = store
        .create_organization(slug, name)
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
    use crate::registry::Registry;
    use crate::store::MemoryStore;

    fn hub(now: Arc<Mutex<OffsetDateTime>>) -> Hub {
        let clock = Box::new(move || *now.lock().expect("clock"));
        Hub::new(
            Registry::empty(),
            Arc::new(MemoryStore::default()),
            None,
            clock,
        )
        .with_password_cost(PasswordCost {
            memory_kib: 8,
            passes: 1,
        })
    }

    fn remembered(hub: &Hub) -> usize {
        hub.accounts.failures.lock().expect("failures lock").len()
    }

    #[test]
    fn an_older_request_does_not_make_the_sweep_run_again() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let hub = hub(Arc::clone(&now));
        let accounts = &hub.accounts;
        let start = *now.lock().expect("clock");
        let mut failures = accounts.failures.lock().expect("failures lock");
        let stale = || Failures {
            count: 1,
            since: start - Duration::seconds(1000),
            window: 1,
        };
        // Times 100, 101, 100, 101 (seconds from start): only the first two may scan.
        accounts.sweep(&mut failures, start);
        accounts.sweep(&mut failures, start + Duration::seconds(1));
        failures.insert("stale".to_owned(), stale());
        accounts.sweep(&mut failures, start);
        accounts.sweep(&mut failures, start + Duration::seconds(1));
        assert!(
            failures.contains_key("stale"),
            "no second scan in the same second"
        );
        accounts.sweep(&mut failures, start + Duration::seconds(2));
        assert!(
            !failures.contains_key("stale"),
            "the next second still cleans up"
        );
    }

    #[test]
    fn a_long_count_survives_the_end_of_a_shorter_one() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let hub = hub(Arc::clone(&now));
        let accounts = &hub.accounts;
        let start = *now.lock().expect("clock");

        for _ in 0..2 {
            accounts.count("long", start, 600);
        }
        // A count with a window shorter than the long one starts after the shorter lockout time.
        let later = start + Duration::seconds(NAME_LOCKOUT_SECONDS + 1);
        accounts.count("short", later, 60);
        assert_eq!(
            accounts.failures.lock().expect("failures lock")["long"].count,
            2,
            "the long count is kept for its whole window"
        );
    }

    #[test]
    fn a_login_name_cannot_touch_another_counter() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let hub = hub(Arc::clone(&now));
        for i in 0..MAX_MAILS_PER_DAY {
            let at = *now.lock().expect("clock");
            assert!(hub.accounts.mail_allowed(&format!("p{i}@example.org"), at));
            *now.lock().expect("clock") += Duration::seconds(1);
        }
        *now.lock().expect("clock") += Duration::seconds(NAME_LOCKOUT_SECONDS);
        assert!(hub.login("mail:day", "wrong").is_err());
        let at = *now.lock().expect("clock");
        assert!(!hub.accounts.mail_allowed("late@example.org", at));
    }

    #[test]
    fn a_flood_of_new_sources_stops_growing_the_counters() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let hub = hub(Arc::clone(&now));
        let at = *now.lock().expect("clock");
        for i in 0..MAX_COUNTERS {
            assert!(
                hub.accounts
                    .count_if_under(&format!("src-x:{i}"), at, 1, 60)
            );
        }
        // New sources are not remembered and share one allowance; a known one keeps its own.
        for i in 0..SHARED_ALLOWANCES {
            assert!(
                hub.accounts
                    .count_if_under(&format!("src-x:new{i}"), at, 1, 60)
            );
        }
        assert!(!hub.accounts.count_if_under("src-x:more", at, 1, 60));
        assert!(hub.accounts.count_if_under("src-y:more", at, 1, 60));
        assert_eq!(remembered(&hub), MAX_COUNTERS + 2);
        assert!(!hub.accounts.count_if_under("src-x:0", at, 1, 60));
        // Global caps and failures are counted all the same.
        assert!(hub.accounts.count_if_under("pair-start:*", at, 1, 60));
        assert!(!hub.accounts.count_if_under("pair-start:*", at, 1, 60));
        hub.accounts.count("failure", at, 60);
        assert_eq!(remembered(&hub), MAX_COUNTERS + 4);
        let later = at + Duration::seconds(61);
        assert!(hub.accounts.count_if_under("src-x:new", later, 1, 60));
        assert_eq!(remembered(&hub), 1);
    }

    #[test]
    fn old_counts_are_looked_for_once_a_second() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let hub = hub(Arc::clone(&now));
        let at = *now.lock().expect("clock");
        hub.accounts.count("first", at, 60);
        // Over at once, but the map was already looked through in this second.
        hub.accounts.count("gone", at, 0);
        hub.accounts.count("second", at, 60);
        assert_eq!(remembered(&hub), 3);
        hub.accounts.count("third", at + Duration::seconds(1), 60);
        assert_eq!(remembered(&hub), 3);
    }

    #[test]
    fn a_day_of_mail_has_a_ceiling() {
        let start = OffsetDateTime::now_utc();
        let hub = hub(Arc::new(Mutex::new(start)));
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
    fn counting_stops_at_the_limit_in_one_step() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let hub = hub(Arc::clone(&now));
        let at = *now.lock().expect("clock");
        let allowed = (0..5)
            .filter(|_| hub.accounts.count_if_under("k", at, 3, 60))
            .count();
        assert_eq!(allowed, 3);
    }

    #[test]
    fn wrong_logins_cannot_fill_the_memory_of_the_hub() {
        let now = Arc::new(Mutex::new(OffsetDateTime::now_utc()));
        let hub = hub(Arc::clone(&now));

        // A name no account can have is refused like any other, but not remembered by name.
        let huge = "x".repeat(60_000);
        assert_eq!(
            hub.login(&huge, "whatever").err(),
            Some(LoginError::BadCredentials)
        );
        assert_eq!(remembered(&hub), 1, "only the count for all names");

        for name in ["a", "b", "c"] {
            assert!(hub.login(name, "whatever").is_err());
        }
        assert_eq!(remembered(&hub), 4);

        // Once their lockout time has passed, old failures are forgotten at the next one.
        *now.lock().expect("clock") += Duration::seconds(NAME_LOCKOUT_SECONDS);
        assert!(hub.login("d", "whatever").is_err());
        assert_eq!(
            remembered(&hub),
            2,
            "the new name and the count for all names"
        );
    }
}
