//! Sending mail. The Hub hands a message to a [`Mailer`]: Azure Communication Services in a
//! deployment, the in-memory one in tests.

use std::sync::Mutex;

#[derive(Clone, PartialEq, Eq)]
pub struct Mail {
    pub to: String,
    pub subject: String,
    /// The plain text part.
    pub body: String,
    pub html: String,
    pub reply_to: Option<String>,
}

/// Where replies go when nothing else is set.
pub(crate) const SUPPORT: &str = "support@contestkeeper.com";

// The text and the HTML carry one-time links, so they stay out of anything printed with `{:?}`.
impl std::fmt::Debug for Mail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mail")
            .field("to", &self.to)
            .field("subject", &self.subject)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct MailError(pub String);

impl std::fmt::Display for MailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub trait Mailer: Send + Sync {
    /// # Errors
    /// When the mail could not be handed over.
    fn send(&self, mail: Mail) -> Result<(), MailError>;
}

/// Keeps every mail, for tests.
#[derive(Default)]
pub struct MemoryMailer {
    sent: Mutex<Vec<Mail>>,
}

impl MemoryMailer {
    #[must_use]
    pub fn sent(&self) -> Vec<Mail> {
        self.sent.lock().expect("mail lock").clone()
    }

    /// The newest mail to this address.
    #[must_use]
    pub fn last_to(&self, to: &str) -> Option<Mail> {
        self.sent().into_iter().rev().find(|mail| mail.to == to)
    }
}

impl Mailer for MemoryMailer {
    fn send(&self, mail: Mail) -> Result<(), MailError> {
        self.sent.lock().expect("mail lock").push(mail);
        Ok(())
    }
}

/// Prints every mail, links included, to standard output. For a developer's machine only: the
/// links in it open accounts.
pub struct ConsoleMailer;

impl Mailer for ConsoleMailer {
    // Printing is the whole point of this mailer.
    #[allow(clippy::print_stdout)]
    fn send(&self, mail: Mail) -> Result<(), MailError> {
        println!(
            "--- mail to {} ---\n{}\n\n{}\n---",
            mail.to, mail.subject, mail.body
        );
        Ok(())
    }
}

/// The token after `marker` in a mail body, for tests (`#verify=`, `#reset=`).
#[must_use]
pub fn token_after(body: &str, marker: &str) -> Option<String> {
    let rest = body.split_once(marker)?.1;
    Some(
        rest.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect(),
    )
}
