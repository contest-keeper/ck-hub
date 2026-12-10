//! Two-factor sign-in with an authenticator app (RFC 6238: HMAC-SHA1, 6 digits, 30 seconds).
//!
//! The secret is kept sealed with the Hub's `CK_SECRET_KEY`, never in plain text, and the Hub
//! refuses to turn two-factor on without that key. An enrolled account needs a code at login, so
//! every session of it is already two-factor. [`Hub::check_totp`] also serves the routes that want
//! a fresh code for one action (`routes::totp::require_totp_in`).

use argon2::{Argon2, PasswordVerifier};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use time::OffsetDateTime;

use crate::accounts::{Account, NAME_LOCKOUT_SECONDS};
use crate::hub::Hub;
use crate::store::{StoreError, User};

const STEP_SECONDS: i64 = 30;
const DIGITS: u32 = 6;
const SECRET_BYTES: usize = 20;
/// Wrong codes tried for one account before it waits [`NAME_LOCKOUT_SECONDS`]. A code has only a
/// million values, so without this limit a stolen password would be enough.
const MAX_FAILED_CODES: u32 = 5;

#[derive(Debug, PartialEq, Eq)]
pub enum TotpError {
    /// A wrong, old or already used code.
    WrongCode,
    TooManyAttempts,
    /// Turning two-factor on needs the account's password too: a stolen session must not be able
    /// to lock the owner out with an authenticator of its own.
    WrongPassword,
    /// Two-factor is not on for this account.
    NotEnrolled,
    AlreadyEnrolled,
    /// The Hub has no `CK_SECRET_KEY`, or the store failed.
    Unavailable,
}

fn aad(user_id: &str) -> String {
    format!("totp:{user_id}")
}

fn code_at(secret: &[u8], step: u64) -> u32 {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(&step.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = usize::from(digest[digest.len() - 1] & 0x0f);
    let word = u32::from_be_bytes([
        digest[offset] & 0x7f,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]);
    word % 10u32.pow(DIGITS)
}

/// The step `code` is valid for, one step either side of `now` allowed for clock drift.
fn matching_step(secret: &[u8], now: OffsetDateTime, code: &str) -> Option<u64> {
    // Exactly six digits: no sign, no spaces, so "+12345" or " 12345" never parses.
    if code.len() != DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let code: u32 = code.parse().ok()?;
    let now_step = u64::try_from(now.unix_timestamp() / STEP_SECONDS).ok()?;
    (now_step.saturating_sub(1)..=now_step + 1).find(|&step| code_at(secret, step) == code)
}

fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let (mut out, mut buffer, mut bits) = (String::new(), 0u32, 0u32);
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[((buffer >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(ALPHABET[((buffer << (5 - bits)) & 31) as usize]));
    }
    out
}

/// What the browser shows to the person who turns two-factor on.
pub struct TotpEnrolment {
    pub secret: String,
    pub uri: String,
    /// The same secret, sealed. Nothing is kept until the person proves the app works, so the
    /// browser hands this back with the first code.
    pub pending: String,
}

impl Hub {
    fn totp_secret(&self, user_id: &str, sealed: &str) -> Option<Vec<u8>> {
        let text = self.secrets.as_ref()?.open(&aad(user_id), sealed)?;
        STANDARD.decode(text).ok()
    }

    fn user_of(&self, account: &Account) -> Result<User, TotpError> {
        let failed = |error: StoreError| {
            tracing::error!("{error}");
            TotpError::Unavailable
        };
        self.store
            .user(&account.id)
            .map_err(failed)?
            .ok_or(TotpError::Unavailable)
    }

    /// Checks a code against `secret`: at most [`MAX_FAILED_CODES`] wrong ones per account in a
    /// window, and a code that was accepted once is never accepted again.
    fn verify_code(&self, user_id: &str, secret: &[u8], code: &str) -> Result<(), TotpError> {
        let now = (self.clock)();
        let limiter = self.rate_limiter("totp", MAX_FAILED_CODES, NAME_LOCKOUT_SECONDS);
        // The attempt is taken before the code is looked at, in one step, so parallel requests
        // cannot all pass a check before any of them is counted. A right code gives it back.
        limiter.check(user_id, now, TotpError::TooManyAttempts)?;
        let mut last = self.accounts.totp_steps.lock().expect("totp steps");
        // A step at or before the last accepted one is a replay of a code someone may have seen.
        let fresh = matching_step(secret, now, code).filter(|step| last.get(user_id) < Some(step));
        if let Some(step) = fresh {
            last.insert(user_id.to_owned(), step);
            limiter.clear(user_id);
            Ok(())
        } else {
            Err(TotpError::WrongCode)
        }
    }

    /// Whether `code` is a fresh code of the user's authenticator. The login and the routes that
    /// ask for a code per action both end here. A secret that cannot be opened fails closed.
    pub(crate) fn check_totp(&self, user: &User, code: &str) -> Result<(), TotpError> {
        let sealed = user.totp.as_deref().ok_or(TotpError::NotEnrolled)?;
        let secret = self
            .totp_secret(&user.id, sealed)
            .ok_or(TotpError::Unavailable)?;
        self.verify_code(&user.id, &secret, code)
    }

    /// Checks a fresh code of the account's authenticator: the one guard for an action that must
    /// not run on a session alone (`routes::totp::require_totp_in` reads it from `X-CK-TOTP`).
    pub fn check_account_totp(&self, account: &Account, code: &str) -> Result<(), TotpError> {
        self.check_totp(&self.user_of(account)?, code)
    }

    /// Whether the account has two-factor on, for the page's menu.
    pub fn totp_enabled(&self, account: &Account) -> Result<bool, TotpError> {
        Ok(self.user_of(account)?.totp.is_some())
    }

    pub fn totp_begin(&self, account: &Account) -> Result<TotpEnrolment, TotpError> {
        if self.user_of(account)?.totp.is_some() {
            return Err(TotpError::AlreadyEnrolled);
        }
        let secrets = self.secrets.as_ref().ok_or(TotpError::Unavailable)?;
        let mut secret = [0u8; SECRET_BYTES];
        getrandom::fill(&mut secret).map_err(|_| TotpError::Unavailable)?;
        let pending = secrets
            .seal(&aad(&account.id), &STANDARD.encode(secret))
            .ok_or(TotpError::Unavailable)?;
        let secret = base32(&secret);
        let uri = format!(
            "otpauth://totp/Contest%20Keeper:{}?secret={secret}&issuer=Contest%20Keeper",
            account.email.replace('@', "%40").replace('+', "%2B")
        );
        Ok(TotpEnrolment {
            secret,
            uri,
            pending,
        })
    }

    /// Turns two-factor on once the first code is right, and ends every session of the account.
    pub fn totp_enable(
        &self,
        account: &Account,
        password: &str,
        pending: &str,
        code: &str,
    ) -> Result<(), TotpError> {
        let user = self.user_of(account)?;
        if user.totp.is_some() {
            return Err(TotpError::AlreadyEnrolled);
        }
        // Wrong passwords count against the same limit as wrong codes.
        let limiter = self.rate_limiter("totp", MAX_FAILED_CODES, NAME_LOCKOUT_SECONDS);
        let now = (self.clock)();
        limiter.check(&account.id, now, TotpError::TooManyAttempts)?;
        let right = Argon2::default()
            .verify_password(password.as_bytes(), user.password_hash.as_str())
            .is_ok();
        if !right {
            return Err(TotpError::WrongPassword);
        }
        // The attempt is given back: the code check below takes its own.
        limiter.clear(&account.id);
        let secret = self
            .totp_secret(&account.id, pending)
            .ok_or(TotpError::WrongCode)?;
        self.verify_code(&account.id, &secret, code)?;
        self.set_totp(account, Some(pending), "turned on two-factor sign-in")
    }

    pub fn totp_disable(&self, account: &Account, code: &str) -> Result<(), TotpError> {
        self.check_account_totp(account, code)?;
        self.set_totp(account, None, "turned off two-factor sign-in")
    }

    fn set_totp(
        &self,
        account: &Account,
        sealed: Option<&str>,
        what: &str,
    ) -> Result<(), TotpError> {
        let failed = |error: StoreError| {
            tracing::error!("{error}");
            TotpError::Unavailable
        };
        self.store.set_totp(&account.id, sealed).map_err(failed)?;
        // A session opened before the change may belong to someone who only knew the password.
        self.store.delete_sessions_of(&account.id).map_err(failed)?;
        for membership in self.store.memberships(&account.id).map_err(failed)? {
            self.note(
                &membership.organization.id,
                &account.email,
                what.to_owned(),
                None,
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rfc_6238_vector_gives_the_same_code() {
        // RFC 6238 appendix B, SHA-1, T = 59 s: 94287082, so 287082 with six digits.
        let secret = b"12345678901234567890";
        assert_eq!(code_at(secret, 59 / 30), 287_082);
        let at = OffsetDateTime::from_unix_timestamp(59).expect("time");
        assert_eq!(matching_step(secret, at, "287082"), Some(1));
        assert_eq!(base32(secret), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
    }

    #[test]
    fn only_six_digits_one_step_either_side_are_accepted() {
        let secret = b"12345678901234567890";
        let at = |s| OffsetDateTime::from_unix_timestamp(s).expect("time");
        // The code of step 1 (30..60 s) still counts at the start of step 3 minus a second.
        assert!(matching_step(secret, at(89), "287082").is_some());
        assert!(matching_step(secret, at(120), "287082").is_none());
        for bad in [
            "",
            "28708",
            "2870822",
            "+28708",
            " 87082",
            "28708a",
            "٢٨٧٠٨٢",
        ] {
            assert!(matching_step(secret, at(59), bad).is_none(), "{bad:?}");
        }
    }
}
