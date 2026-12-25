//! Sign-up, email confirmation and password reset.

use time::{Duration, OffsetDateTime};

use crate::accounts::{MIN_PASSWORD_LENGTH, hash, token_hash, unavailable, valid_email};
use crate::hub::Hub;
use crate::letters::{self, Letter};
use crate::store::{NewUser, StoreError, TokenPurpose, User};

pub const VERIFY_LIFETIME_HOURS: i64 = 24;
pub const RESET_LIFETIME_MINUTES: i64 = 60;
/// Accounts nobody confirmed are removed after this long.
pub const UNVERIFIED_LIFETIME_HOURS: i64 = 48;
/// How long a confirmed sign-up waits for approval before it is removed.
pub const PENDING_LIFETIME_DAYS: i64 = 30;

#[derive(Debug, PartialEq, Eq)]
pub enum SignupError {
    BadEmail,
    PasswordTooShort,
    /// The Hub was started without a way to send mail.
    MailNotSetUp,
    Unavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TokenError {
    /// Unknown, used, ended, or made for something else. The reasons look the same.
    Invalid,
    PasswordTooShort,
    Unavailable,
}

fn store_failed(error: &StoreError) {
    unavailable(error);
}

impl Hub {
    /// Makes an unverified account and mails its link. The answer is the same for an address that
    /// already has an account, so nobody can use this to find out who has one.
    ///
    /// # Errors
    /// For a bad email or password, a Hub that cannot send mail, or a store that failed.
    pub fn register_account(&self, email: &str, password: &str) -> Result<(), SignupError> {
        if self.mailer.is_none() {
            return Err(SignupError::MailNotSetUp);
        }
        if !valid_email(email) {
            return Err(SignupError::BadEmail);
        }
        if password.chars().count() < MIN_PASSWORD_LENGTH {
            return Err(SignupError::PasswordTooShort);
        }
        let now = (self.clock)();
        let failed = |error: StoreError| {
            store_failed(&error);
            SignupError::Unavailable
        };
        self.store
            .delete_expired_email_tokens(now)
            .map_err(failed)?;
        self.store
            .delete_unverified_users_before(now - Duration::hours(UNVERIFIED_LIFETIME_HOURS))
            .map_err(failed)?;
        // Hashed even when the address is taken, so both answers take as long.
        let password_hash = hash(self.accounts.cost, password).map_err(|error| {
            tracing::error!("cannot hash a password: {error}");
            SignupError::Unavailable
        })?;
        let created = self
            .store
            .create_user(NewUser {
                email: email.to_owned(),
                password_hash,
                email_verified_at: None,
                created_at: now,
                pending: true,
            })
            .map_err(failed)?;
        let user = match created {
            Some(user) => user,
            None => match self.store.user_by_email(email).map_err(failed)? {
                Some(user) => user,
                None => return Ok(()),
            },
        };
        if user.email_verified_at.is_none() {
            self.mail_token(&user, TokenPurpose::Verify, now)
        } else {
            self.mail_notice(&user, now);
            Ok(())
        }
    }

    /// Confirms the account the link was made for and sets its password.
    ///
    /// Guard: anyone can sign up with someone else's address, so the password typed then proves
    /// nothing. Only the one given with the mailed link counts, or a stranger's would open the account.
    ///
    /// # Errors
    /// For a password that is too short, a link that is not valid, or a store that failed.
    pub fn verify_email(&self, token: &str, password: &str) -> Result<(), TokenError> {
        let now = (self.clock)();
        let user_id =
            self.take_token_and_set_password(token, password, TokenPurpose::Verify, now)?;
        self.store
            .mark_email_verified(&user_id, now)
            .map_err(|error| {
                store_failed(&error);
                TokenError::Unavailable
            })
    }

    /// Mails a reset link if the address has an account. Says nothing either way.
    ///
    /// # Errors
    /// For a Hub that cannot send mail, or a store that failed.
    pub fn request_password_reset(&self, email: &str) -> Result<(), SignupError> {
        if self.mailer.is_none() {
            return Err(SignupError::MailNotSetUp);
        }
        let user = self.store.user_by_email(email).map_err(|error| {
            store_failed(&error);
            SignupError::Unavailable
        })?;
        match user {
            Some(user) => self.mail_token(&user, TokenPurpose::Reset, (self.clock)()),
            None => Ok(()),
        }
    }

    /// Sets a new password with a reset link. Ends every session of the account, clears its login
    /// lockout, and counts the address as confirmed.
    ///
    /// # Errors
    /// For a password that is too short, a link that is not valid, or a store that failed.
    pub fn reset_password(&self, token: &str, password: &str) -> Result<(), TokenError> {
        let now = (self.clock)();
        let failed = |error: StoreError| {
            store_failed(&error);
            TokenError::Unavailable
        };
        let user_id =
            self.take_token_and_set_password(token, password, TokenPurpose::Reset, now)?;
        // Sessions end first; the notice goes out even when that fails, and is not counted against
        // the mail limit, so a reset someone else made does not go unnoticed.
        let ended = self.store.delete_sessions_of(&user_id);
        if self.mailer.is_some()
            && let Ok(Some(user)) = self.store.user(&user_id)
        {
            self.send(&user.email, &Letter::PasswordChanged { at: now });
        }
        ended.map_err(failed)?;
        self.store
            .mark_email_verified(&user_id, now)
            .map_err(failed)?;
        if let Some(user) = self.store.user(&user_id).map_err(failed)? {
            self.accounts.clear_failed_logins(&user.email);
        }
        Ok(())
    }

    /// Uses up a mailed link and sets the password given with it. Returns the account's id.
    fn take_token_and_set_password(
        &self,
        token: &str,
        password: &str,
        purpose: TokenPurpose,
        now: OffsetDateTime,
    ) -> Result<String, TokenError> {
        // Checked first, so a mistyped short password does not use the link up.
        if password.chars().count() < MIN_PASSWORD_LENGTH {
            return Err(TokenError::PasswordTooShort);
        }
        let failed = |error: StoreError| {
            store_failed(&error);
            TokenError::Unavailable
        };
        let user_id = self
            .store
            .take_email_token(&token_hash(token), purpose, now)
            .map_err(failed)?
            .ok_or(TokenError::Invalid)?;
        let password_hash = hash(self.accounts.cost, password).map_err(|error| {
            tracing::error!("cannot hash a password: {error}");
            TokenError::Unavailable
        })?;
        self.store
            .set_password_hash(&user_id, &password_hash)
            .map_err(failed)?;
        Ok(user_id)
    }

    /// For someone who tried to sign up with an address that already has an account.
    fn mail_notice(&self, user: &User, now: OffsetDateTime) {
        if !self.accounts.signup_mail_allowed(&user.email, now) {
            return;
        }
        self.send(&user.email, &Letter::AlreadyRegistered);
    }

    fn mail_token(
        &self,
        user: &User,
        purpose: TokenPurpose,
        now: OffsetDateTime,
    ) -> Result<(), SignupError> {
        // Over the limit nothing is sent and nothing says so. A sign-up is open to anyone, so its
        // mail has a smaller share of the day.
        let allowed = match purpose {
            TokenPurpose::Verify => self.accounts.signup_mail_allowed(&user.email, now),
            TokenPurpose::Reset => self.accounts.mail_allowed(&user.email, now),
        };
        if !allowed {
            return Ok(());
        }
        let token = ck_crypto::generate_stick_token();
        let token = token.expose();
        let (lifetime, letter) = match purpose {
            TokenPurpose::Verify => (
                Duration::hours(VERIFY_LIFETIME_HOURS),
                Letter::Verify { token },
            ),
            TokenPurpose::Reset => (
                Duration::minutes(RESET_LIFETIME_MINUTES),
                Letter::Reset { token },
            ),
        };
        self.store
            .put_email_token(&token_hash(token), &user.id, purpose, now + lifetime)
            .map_err(|error| {
                store_failed(&error);
                SignupError::Unavailable
            })?;
        self.send(&user.email, &letter);
        Ok(())
    }

    /// A mail that cannot be sent is logged, not reported to the caller: the answer must not
    /// depend on it.
    pub(crate) fn send(&self, to: &str, letter: &Letter) {
        if let Some((mailer, hub)) = &self.mailer
            && let Err(error) = mailer.send(letters::write(
                letter,
                to,
                hub,
                self.legal_url.as_deref(),
                self.support.as_deref(),
            ))
        {
            tracing::error!("cannot send mail: {error}");
        }
    }
}
