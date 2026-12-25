//! The wording and layout of every mail the Hub sends. The Hub does not know a reader's language,
//! so every mail is in English.

use std::fmt::Write;

use time::OffsetDateTime;

use crate::accounts::MAX_EMAIL_LENGTH;
use crate::invite::INVITATION_LIFETIME_DAYS;
use crate::mail::Mail;
use crate::signup::{RESET_LIFETIME_MINUTES, UNVERIFIED_LIFETIME_HOURS, VERIFY_LIFETIME_HOURS};
use crate::store::Role;

const MAX_NAME_IN_MAIL: usize = 100;
const MAX_NAME_IN_SUBJECT: usize = 60;

/// What a mail is about. The names and addresses in it come from people and are not trusted.
pub(crate) enum Letter<'a> {
    Verify {
        token: &'a str,
    },
    Reset {
        token: &'a str,
    },
    PasswordChanged {
        at: OffsetDateTime,
    },
    AlreadyRegistered,
    AlreadyMember {
        organization: &'a str,
        inviter: &'a str,
    },
    /// Without an inviter it is platform staff asking the first owner of a new organization.
    Invitation {
        organization: &'a str,
        inviter: Option<&'a str>,
        role: Role,
        token: &'a str,
    },
}

/// The words of a mail.
struct Part {
    title: String,
    paragraphs: Vec<String>,
    button: &'static str,
    /// Why the reader got it, and what to do if they did not expect it.
    why: &'static str,
}

struct Content {
    subject: String,
    link: String,
    part: Part,
}

fn part(
    title: impl Into<String>,
    paragraphs: Vec<String>,
    button: &'static str,
    why: &'static str,
) -> Part {
    Part {
        title: title.into(),
        paragraphs,
        button,
        why,
    }
}

/// One line of at most `max` characters, without characters that break a line or reorder text.
fn clean(text: &str, max: usize) -> String {
    let visible: String = text
        .chars()
        .map(|c| match c {
            c if c.is_control() => ' ',
            '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{feff}' => ' ',
            c => c,
        })
        .collect();
    let line = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max {
        line
    } else {
        line.chars().take(max - 1).chain(['…']).collect()
    }
}

#[allow(clippy::too_many_lines)] // all the wording in one place, so it can be read as a whole
fn content(letter: &Letter, hub: &str) -> Content {
    let home = format!("{hub}/");
    match *letter {
        Letter::Verify { token } => Content {
            subject: "Keeper Hub: confirm your email".into(),
            link: format!("{hub}/#verify={token}"),
            part: part(
                "Confirm your email address",
                vec![
                    "Open this link to confirm the email address of your Keeper Hub account and choose its password."
                        .into(),
                    format!(
                        "The link works once, for {VERIFY_LIFETIME_HOURS} hours. An account that \
                             is not confirmed within {UNVERIFIED_LIFETIME_HOURS} hours may be removed."
                    ),
                ],
                "Confirm email",
                "You received this because someone signed up to Keeper Hub with this address. \
                     If it was not you, ignore this email and do not open the link.",
            ),
        },
        Letter::Reset { token } => Content {
            subject: "Keeper Hub: reset your password".into(),
            link: format!("{hub}/#reset={token}"),
            part: part(
                "Reset your password",
                vec![
                    "Open this link to choose a new password.".into(),
                    format!("The link works once, for {RESET_LIFETIME_MINUTES} minutes."),
                ],
                "Choose a new password",
                "You received this because someone asked to reset the password of the Keeper \
                     Hub account with this address. If it was not you, ignore this email: your \
                     password stays as it is.",
            ),
        },
        Letter::PasswordChanged { at } => {
            let at = format!(
                "{} {:02}:{:02} UTC",
                at.to_offset(time::UtcOffset::UTC).date(),
                at.to_offset(time::UtcOffset::UTC).hour(),
                at.to_offset(time::UtcOffset::UTC).minute()
            );
            Content {
                subject: "Keeper Hub: your password was changed".into(),
                link: home,
                part: part(
                    "Your password was changed",
                    vec![
                        format!(
                            "The password of the Keeper Hub account with this address was \
                                 changed on {at}, using a reset link sent to this address."
                        ),
                        "If you did this, there is nothing more to do. If you did not, open \
                             Keeper Hub, choose \"Forgot password\" to set a new one, change the \
                             password of your email account too, and tell the owner of your \
                             organization."
                            .into(),
                    ],
                    "Open Keeper Hub",
                    "You received this security notice because the password of your account \
                         changed.",
                ),
            }
        }
        Letter::AlreadyRegistered => Content {
            subject: "Keeper Hub: you already have an account".into(),
            link: home,
            part: part(
                "You already have an account",
                vec![
                    "An account with this address already exists, so no new one was made. \
                         Please log in. If you have forgotten your password, choose \"Forgot \
                         password\"."
                        .into(),
                ],
                "Log in",
                "You received this because someone tried to sign up to Keeper Hub with this \
                     address. If it was not you, you may ignore this email: nothing changed.",
            ),
        },
        Letter::AlreadyMember {
            organization,
            inviter,
        } => {
            let subject = clean(organization, MAX_NAME_IN_SUBJECT);
            let organization = clean(organization, MAX_NAME_IN_MAIL);
            let inviter = clean(inviter, MAX_EMAIL_LENGTH);
            Content {
                subject: format!("Keeper Hub: you are already in {subject}"),
                link: home,
                part: part(
                    "You are already a member",
                    vec![format!(
                        "{inviter} invited this address to {organization} on Keeper Hub, but \
                             it is already a member. Nothing changed. Please log in."
                    )],
                    "Log in",
                    "You received this because a member of that organization entered your \
                         address. If you did not expect it, you may ignore this email.",
                ),
            }
        }
        Letter::Invitation {
            organization,
            inviter,
            role,
            token,
        } => {
            let subject = clean(organization, MAX_NAME_IN_SUBJECT);
            let organization = clean(organization, MAX_NAME_IN_MAIL);
            let inviter = inviter.map_or_else(
                || "A Keeper Hub administrator".to_owned(),
                |inviter| clean(inviter, MAX_EMAIL_LENGTH),
            );
            Content {
                subject: format!("Keeper Hub: invitation to {subject}"),
                link: format!("{hub}/#invite={token}"),
                part: part(
                    "You are invited",
                    vec![
                        format!(
                            "{inviter} invited you to {organization} on Keeper Hub, with the \
                                 role {}.",
                            role.as_str()
                        ),
                        format!(
                            "Open the link and log in with this address (make an account first \
                                 if you have none). The link works once, for \
                                 {INVITATION_LIFETIME_DAYS} days."
                        ),
                    ],
                    "Open the invitation",
                    "You received this because your address was invited. If you did not \
                         expect it, ignore this email: you join nothing unless you accept.",
                ),
            }
        }
    }
}

/// The footer's links: label and address.
fn legal_links(legal: Option<&str>) -> Vec<(&'static str, String)> {
    legal.map_or_else(Vec::new, |base| {
        vec![
            ("Privacy notice", format!("{base}/privacy/")),
            ("Terms", format!("{base}/terms/")),
        ]
    })
}

const SENT_BY: &str = "Sent automatically by Keeper Hub at";

const HELP: &str = "Questions:";

fn text(content: &Content, hub: &str, legal: Option<&str>, support: Option<&str>) -> String {
    let mut out = String::new();
    {
        let part = &content.part;
        let _ = write!(out, "{}\n\n", part.title);
        for paragraph in &part.paragraphs {
            let _ = write!(out, "{paragraph}\n\n");
        }
        let _ = write!(
            out,
            "{}:\n{}\n\n{}\n\n----\n\n",
            part.button, content.link, part.why
        );
    }
    let _ = writeln!(out, "{SENT_BY} {hub}/");
    if let Some(support) = support {
        let _ = writeln!(out, "{HELP} {support}");
    }
    for (label, url) in legal_links(legal) {
        let _ = writeln!(out, "{label}: {url}");
    }
    out
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

// Colours are the Hub's own tokens (page/ck.css). The inline ones are the light look; a client
// that follows the reader's dark mode takes the ones in the style block. No images at all.
const STYLE: &str = "@media (prefers-color-scheme: dark) {\
.page{background:#101316!important}\
.card{background:#181c20!important;border-color:#383e43!important;border-top-color:#14a3a0!important}\
.rule{border-color:#383e43!important}\
.text{color:#e6e8ea!important}\
.muted{color:#a7adb4!important}\
.link{color:#66d2ce!important}\
.button{background:#51c6c2!important;color:#001616!important}}";

fn html(content: &Content, hub: &str, legal: Option<&str>, support: Option<&str>) -> String {
    let link = escape(&content.link);
    let mut body = String::new();
    {
        let part = &content.part;
        let _ = write!(
            body,
            "<div class=\"rule\" style=\"border-bottom:1px solid #d3d6da;padding:0 0 8px;margin:0 0 20px\">\
             <h1 class=\"text\" style=\"font-size:20px;line-height:1.3;margin:0 0 12px;color:#161a1f\">{}</h1>",
            escape(&part.title)
        );
        for paragraph in &part.paragraphs {
            let _ = write!(
                body,
                "<p class=\"text\" style=\"margin:0 0 12px;color:#161a1f\">{}</p>",
                escape(paragraph)
            );
        }
        let _ = write!(
            body,
            "<p style=\"margin:16px 0 12px\"><a class=\"button\" href=\"{link}\" style=\"display:inline-block;\
             padding:12px 20px;border-radius:6px;background:#0a6f6c;color:#ffffff;font-weight:600;\
             text-decoration:none\">{}</a></p>\
             <p style=\"margin:0 0 12px;font-size:13px;word-break:break-all\">\
             <a class=\"link\" href=\"{link}\" style=\"color:#005f5d\">{link}</a></p>\
             <p class=\"muted\" style=\"margin:0 0 12px;font-size:13px;color:#50585f\">{}</p></div>",
            escape(part.button),
            escape(part.why)
        );
    }
    let home = escape(&format!("{hub}/"));
    let _ = write!(
        body,
        "<p class=\"muted\" style=\"margin:0 0 4px;font-size:12px;color:#50585f\">\
         {SENT_BY} <a class=\"link\" href=\"{home}\" style=\"color:#005f5d\">{home}</a></p>"
    );
    if let Some(support) = support {
        let support = escape(support);
        let _ = write!(
            body,
            "<p class=\"muted\" style=\"margin:4px 0 0;font-size:12px;color:#50585f\">\
             {HELP} <a class=\"link\" href=\"mailto:{support}\" style=\"color:#005f5d\">{support}</a></p>"
        );
    }
    let links: Vec<String> = legal_links(legal)
        .into_iter()
        .map(|(label, url)| {
            format!(
                "<a class=\"link\" href=\"{}\" style=\"color:#005f5d\">{label}</a>",
                escape(&url)
            )
        })
        .collect();
    if !links.is_empty() {
        let _ = write!(
            body,
            "<p class=\"muted\" style=\"margin:8px 0 0;font-size:12px;color:#50585f\">{}</p>",
            links.join(" &middot; ")
        );
    }
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"light dark\">\
         <meta name=\"supported-color-schemes\" content=\"light dark\">\
         <title>{}</title><style>{STYLE}</style></head>\
         <body class=\"page\" style=\"margin:0;padding:0;background:#f6f7f8\">\
         <table role=\"presentation\" class=\"page\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" style=\"background:#f6f7f8\">\
         <tr><td align=\"center\" style=\"padding:24px 12px\">\
         <table role=\"presentation\" class=\"card\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" \
         style=\"max-width:560px;background:#ffffff;border:1px solid #d3d6da;border-top:4px solid #14a3a0;border-radius:8px\">\
         <tr><td align=\"left\" style=\"padding:24px;overflow-wrap:anywhere;font:15px/1.5 Inter,'Segoe UI',Helvetica,Arial,sans-serif\">\
         <p class=\"text\" style=\"margin:0 0 20px;font-weight:700;color:#161a1f\">Keeper Hub</p>\
         {body}</td></tr></table></td></tr></table></body></html>",
        escape(&content.subject)
    )
}

/// The mail for `letter`. `hub` is the address people reach the Hub at and `legal` the one the
/// privacy notice and the terms are under, both without a closing slash.
pub(crate) fn write(
    letter: &Letter,
    to: &str,
    hub: &str,
    legal: Option<&str>,
    support: Option<&str>,
) -> Mail {
    let content = content(letter, hub);
    Mail {
        to: to.to_owned(),
        body: text(&content, hub, legal, support),
        html: html(&content, hub, legal, support),
        reply_to: support.map(str::to_owned),
        subject: content.subject,
    }
}

/// Checks an address that links in mail start with, and drops a closing slash. With `secure`,
/// plain `http` is accepted for a loopback address only.
///
/// # Errors
/// When links made from it would be broken or could lead somewhere else.
pub fn link_base(url: &str, secure: bool) -> Result<String, String> {
    let url = url.trim_end_matches('/');
    let refused = || {
        format!(
            "\"{url}\" must be an {} address without a user name, query or fragment",
            if secure { "https://" } else { "http(s)://" }
        )
    };
    let (scheme, rest) = url.split_once("://").ok_or_else(refused)?;
    let host = rest.split('/').next().unwrap_or_default();
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name,
        _ => host,
    };
    let loopback = matches!(name, "127.0.0.1" | "localhost" | "[::1]");
    let scheme_ok = scheme == "https" || (scheme == "http" && (!secure || loopback));
    let odd = |c: char| c.is_whitespace() || c.is_control() || "?#\"'<>\\".contains(c);
    // A colon left in a name that is not a bracketed address is a port that is not a number.
    let bad_port = name.contains(':') && !name.ends_with(']');
    if !scheme_ok || bad_port || name.is_empty() || host.contains('@') || url.chars().any(odd) {
        return Err(refused());
    }
    Ok(url.to_owned())
}
