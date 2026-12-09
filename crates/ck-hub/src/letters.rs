//! The wording and layout of every mail the Hub sends. The Hub does not know a reader's language,
//! so each mail says everything in English and then in Romanian.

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

/// One language of a mail.
struct Part {
    language: &'static str,
    title: String,
    paragraphs: Vec<String>,
    button: &'static str,
    /// Why the reader got it, and what to do if they did not expect it.
    why: &'static str,
}

struct Content {
    subject: String,
    /// The same address in both languages.
    link: String,
    parts: [Part; 2],
}

fn part(
    language: &'static str,
    title: impl Into<String>,
    paragraphs: Vec<String>,
    button: &'static str,
    why: &'static str,
) -> Part {
    Part {
        language,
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

fn romanian_role(role: Role) -> &'static str {
    match role {
        Role::Owner => "proprietar",
        Role::Admin => "administrator",
        Role::Viewer => "observator",
    }
}

#[allow(clippy::too_many_lines)] // all the wording in one place, so it can be read as a whole
fn content(letter: &Letter, hub: &str) -> Content {
    let home = format!("{hub}/");
    match *letter {
        Letter::Verify { token } => Content {
            subject: "Keeper Hub: confirm your email / confirmă adresa de e-mail".into(),
            link: format!("{hub}/#verify={token}"),
            parts: [
                part(
                    "en",
                    "Confirm your email address",
                    vec![
                        "Open this link to confirm the email address of your Keeper Hub account."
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
                part(
                    "ro",
                    "Confirmați adresa de e-mail",
                    vec![
                        "Deschideți acest link pentru a confirma adresa de e-mail a contului \
                         dumneavoastră Keeper Hub."
                            .into(),
                        format!(
                            "Linkul poate fi folosit o singură dată și este valabil \
                             {VERIFY_LIFETIME_HOURS} de ore. Un cont neconfirmat în \
                             {UNVERIFIED_LIFETIME_HOURS} de ore poate fi șters."
                        ),
                    ],
                    "Confirmă adresa",
                    "Ați primit acest mesaj deoarece cineva a creat un cont Keeper Hub cu această \
                     adresă. Dacă nu ați fost dumneavoastră, ignorați mesajul și nu deschideți \
                     linkul.",
                ),
            ],
        },
        Letter::Reset { token } => Content {
            subject: "Keeper Hub: reset your password / resetarea parolei".into(),
            link: format!("{hub}/#reset={token}"),
            parts: [
                part(
                    "en",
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
                part(
                    "ro",
                    "Resetați parola",
                    vec![
                        "Deschideți acest link pentru a alege o parolă nouă.".into(),
                        format!(
                            "Linkul poate fi folosit o singură dată și este valabil \
                             {RESET_LIFETIME_MINUTES} de minute."
                        ),
                    ],
                    "Alege o parolă nouă",
                    "Ați primit acest mesaj deoarece cineva a cerut resetarea parolei contului \
                     Keeper Hub cu această adresă. Dacă nu ați fost dumneavoastră, ignorați \
                     mesajul: parola rămâne neschimbată.",
                ),
            ],
        },
        Letter::PasswordChanged { at } => {
            let at = format!(
                "{} {:02}:{:02} UTC",
                at.to_offset(time::UtcOffset::UTC).date(),
                at.to_offset(time::UtcOffset::UTC).hour(),
                at.to_offset(time::UtcOffset::UTC).minute()
            );
            Content {
                subject: "Keeper Hub: your password was changed / parola a fost schimbată".into(),
                link: home,
                parts: [
                    part(
                        "en",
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
                    part(
                        "ro",
                        "Parola a fost schimbată",
                        vec![
                            format!(
                                "Parola contului Keeper Hub cu această adresă a fost schimbată la \
                                 {at}, printr-un link de resetare trimis la această adresă."
                            ),
                            "Dacă ați făcut dumneavoastră schimbarea, nu mai trebuie să faceți \
                             nimic. Dacă nu, deschideți Keeper Hub, alegeți „Forgot password” \
                             pentru a stabili o parolă nouă, schimbați și parola contului de \
                             e-mail și anunțați proprietarul organizației."
                                .into(),
                        ],
                        "Deschide Keeper Hub",
                        "Ați primit această notificare de securitate deoarece parola contului \
                         dumneavoastră s-a schimbat.",
                    ),
                ],
            }
        }
        Letter::AlreadyRegistered => Content {
            subject: "Keeper Hub: you already have an account / aveți deja un cont".into(),
            link: home,
            parts: [
                part(
                    "en",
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
                part(
                    "ro",
                    "Aveți deja un cont",
                    vec![
                        "Există deja un cont cu această adresă, așa că nu a fost creat unul nou. \
                         Autentificați-vă. Dacă ați uitat parola, alegeți „Forgot password”."
                            .into(),
                    ],
                    "Autentificare",
                    "Ați primit acest mesaj deoarece cineva a încercat să creeze un cont Keeper \
                     Hub cu această adresă. Dacă nu ați fost dumneavoastră, puteți ignora \
                     mesajul: nu s-a schimbat nimic.",
                ),
            ],
        },
        Letter::AlreadyMember {
            organization,
            inviter,
        } => {
            let subject = clean(organization, MAX_NAME_IN_SUBJECT);
            let organization = clean(organization, MAX_NAME_IN_MAIL);
            let inviter = clean(inviter, MAX_EMAIL_LENGTH);
            Content {
                subject: format!("Keeper Hub: you are already in / sunteți deja în {subject}"),
                link: home,
                parts: [
                    part(
                        "en",
                        "You are already a member",
                        vec![format!(
                            "{inviter} invited this address to {organization} on Keeper Hub, but \
                             it is already a member. Nothing changed. Please log in."
                        )],
                        "Log in",
                        "You received this because a member of that organization entered your \
                         address. If you did not expect it, you may ignore this email.",
                    ),
                    part(
                        "ro",
                        "Sunteți deja membru",
                        vec![format!(
                            "{inviter} a invitat această adresă în {organization} pe Keeper Hub, \
                             dar ea este deja membră. Nu s-a schimbat nimic. Autentificați-vă."
                        )],
                        "Autentificare",
                        "Ați primit acest mesaj deoarece un membru al organizației a introdus \
                         adresa dumneavoastră. Dacă nu vă așteptați la el, îl puteți ignora.",
                    ),
                ],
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
            let (english, romanian) = match inviter {
                Some(inviter) => {
                    let inviter = clean(inviter, MAX_EMAIL_LENGTH);
                    (inviter.clone(), inviter)
                }
                None => (
                    "A Keeper Hub administrator".to_owned(),
                    "Un administrator Keeper Hub".to_owned(),
                ),
            };
            Content {
                subject: format!("Keeper Hub: invitation to / invitație în {subject}"),
                link: format!("{hub}/#invite={token}"),
                parts: [
                    part(
                        "en",
                        "You are invited",
                        vec![
                            format!(
                                "{english} invited you to {organization} on Keeper Hub, with the \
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
                    part(
                        "ro",
                        "Aveți o invitație",
                        vec![
                            format!(
                                "{romanian} v-a invitat în {organization} pe Keeper Hub, cu rolul \
                                 de {}.",
                                romanian_role(role)
                            ),
                            format!(
                                "Deschideți linkul și autentificați-vă cu această adresă (creați \
                                 mai întâi un cont dacă nu aveți). Linkul poate fi folosit o \
                                 singură dată și este valabil {INVITATION_LIFETIME_DAYS} zile."
                            ),
                        ],
                        "Deschide invitația",
                        "Ați primit acest mesaj deoarece adresa dumneavoastră a fost invitată. \
                         Dacă nu vă așteptați la invitație, ignorați mesajul: nu intrați în nicio \
                         organizație dacă nu acceptați.",
                    ),
                ],
            }
        }
    }
}

/// The footer's links: label and address.
fn legal_links(legal: Option<&str>) -> Vec<(&'static str, String)> {
    legal.map_or_else(Vec::new, |base| {
        vec![
            (
                "Privacy notice / Confidențialitate",
                format!("{base}/privacy/"),
            ),
            ("Terms / Termeni", format!("{base}/terms/")),
        ]
    })
}

const SENT_BY: [(&str, &str); 2] = [
    ("en", "Sent automatically by Keeper Hub at"),
    ("ro", "Trimis automat de Keeper Hub de la"),
];

const HELP: [(&str, &str); 2] = [("en", "Questions:"), ("ro", "Întrebări:")];

fn text(content: &Content, hub: &str, legal: Option<&str>, support: Option<&str>) -> String {
    let mut out = String::new();
    for part in &content.parts {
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
    for (_, sentence) in SENT_BY {
        let _ = writeln!(out, "{sentence} {hub}/");
    }
    if let Some(support) = support {
        for (_, label) in HELP {
            let _ = writeln!(out, "{label} {support}");
        }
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
    for part in &content.parts {
        let _ = write!(
            body,
            "<div lang=\"{}\" class=\"rule\" style=\"border-bottom:1px solid #d3d6da;padding:0 0 8px;margin:0 0 20px\">\
             <h1 class=\"text\" style=\"font-size:20px;line-height:1.3;margin:0 0 12px;color:#161a1f\">{}</h1>",
            part.language,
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
    for (language, sentence) in SENT_BY {
        let _ = write!(
            body,
            "<p lang=\"{language}\" class=\"muted\" style=\"margin:0 0 4px;font-size:12px;color:#50585f\">\
             {sentence} <a class=\"link\" href=\"{home}\" style=\"color:#005f5d\">{home}</a></p>"
        );
    }
    if let Some(support) = support {
        let support = escape(support);
        for (language, label) in HELP {
            let _ = write!(
                body,
                "<p lang=\"{language}\" class=\"muted\" style=\"margin:4px 0 0;font-size:12px;color:#50585f\">\n                 {label} <a class=\"link\" href=\"mailto:{support}\" style=\"color:#005f5d\">{support}</a></p>"
            );
        }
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
