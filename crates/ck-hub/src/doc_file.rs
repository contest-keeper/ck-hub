//! A single file from an admin's computer, turned into the docs package form (a `tar.zst` with an
//! `index.html`), and the safe Markdown rendering the preview uses too.

use base64::Engine as _;
use pulldown_cmark::{Event, Options, Parser, Tag, html};

use crate::documentation::DocError;

/// The most a single file may weigh, as the admin sends it.
pub(crate) const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
/// A picture travels inside `index.html` as a `data:` URI, which the preview reads in full (8 MiB).
const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

const STYLE: &str = "body{font:16px/1.5 system-ui,sans-serif;max-width:46rem;margin:2rem auto;padding:0 1rem}\
pre,code{background:#f4f4f4}pre{padding:.75rem;overflow:auto}img{max-width:100%}";

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title><style>{STYLE}</style></head><body>{body}</body></html>",
        escape(title)
    )
}

/// Markdown as a page. Raw HTML in the source becomes visible text, and a link that is not a web,
/// mail or relative address (`javascript:`, `data:`) loses its target.
pub(crate) fn markdown_page(title: &str, source: &str) -> String {
    let events = Parser::new_ext(
        source,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH,
    )
    .map(|event| match event {
        Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Link {
            link_type,
            dest_url: safe_target(dest_url),
            title,
            id,
        }),
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Image {
            link_type,
            dest_url: safe_target(dest_url),
            title,
            id,
        }),
        other => other,
    });
    let mut body = String::new();
    html::push_html(&mut body, events);
    page(title, &body)
}

fn safe_target(url: pulldown_cmark::CowStr<'_>) -> pulldown_cmark::CowStr<'_> {
    let lower = url.trim().to_ascii_lowercase();
    let scheme = lower.split(['/', '?', '#']).next().unwrap_or("");
    if !scheme.contains(':')
        || ["http:", "https:", "mailto:"]
            .iter()
            .any(|s| lower.starts_with(s))
    {
        url
    } else {
        "#".into()
    }
}

fn utf8(bytes: &[u8]) -> Result<&str, DocError> {
    str::from_utf8(bytes)
        .ok()
        .filter(|text| !text.chars().any(|c| c == '\0'))
        .ok_or(DocError::Type)
}

/// One 512-byte ustar header and the padded content of a regular file.
fn tar_entry(out: &mut Vec<u8>, name: &str, data: &[u8]) {
    let mut header = [0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    header[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].fill(b' ');
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(data);
    out.resize(out.len().div_ceil(512) * 512, 0);
}

/// The `tar.zst` package for `filename` (already checked as a plain file name) and its contents.
/// Anything but Markdown, HTML, text, PDF, PNG or JPEG is `DocError::Type`.
pub(crate) fn package(filename: &str, title: &str, bytes: &[u8]) -> Result<Vec<u8>, DocError> {
    if bytes.is_empty() {
        return Err(DocError::Bad("the file is empty"));
    }
    if bytes.len() > MAX_FILE_BYTES {
        return Err(DocError::TooLarge);
    }
    let lower = filename.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map_or("", |(_, ext)| ext);
    let mut files: Vec<(&str, Vec<u8>)> = Vec::new();
    match ext {
        "md" => files.push((
            "index.html",
            markdown_page(title, utf8(bytes)?).into_bytes(),
        )),
        "html" | "htm" => files.push(("index.html", utf8(bytes)?.as_bytes().to_vec())),
        "txt" => files.push((
            "index.html",
            page(title, &format!("<pre>{}</pre>", escape(utf8(bytes)?))).into_bytes(),
        )),
        "png" | "jpg" | "jpeg" => {
            let (mime, ok) = if ext == "png" {
                ("image/png", bytes.starts_with(b"\x89PNG\r\n\x1a\n"))
            } else {
                ("image/jpeg", bytes.starts_with(&[0xff, 0xd8, 0xff]))
            };
            if !ok {
                return Err(DocError::Type);
            }
            if bytes.len() > MAX_IMAGE_BYTES {
                return Err(DocError::TooLarge);
            }
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            let body = format!(
                "<img alt=\"{}\" src=\"data:{mime};base64,{data}\">",
                escape(title)
            );
            files.push(("index.html", page(title, &body).into_bytes()));
        }
        "pdf" => {
            if !(bytes.starts_with(b"%PDF-1.") || bytes.starts_with(b"%PDF-2.")) {
                return Err(DocError::Type);
            }
            let body = format!(
                "<h1>{0}</h1><p><a href=\"document.pdf\">Open the PDF</a></p>",
                escape(title)
            );
            files.push(("index.html", page(title, &body).into_bytes()));
            files.push(("document.pdf", bytes.to_vec()));
        }
        _ => return Err(DocError::Type),
    }
    let mut tar = Vec::new();
    for (name, data) in &files {
        tar_entry(&mut tar, name, data);
    }
    tar.resize(tar.len() + 1024, 0);
    zstd::stream::encode_all(tar.as_slice(), 3).map_err(|_| DocError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_cannot_carry_script_or_active_links() {
        let page = markdown_page(
            "T<script>",
            "# Hi\n\n<script>alert(1)</script>\n\nx <img src=x onerror=alert(2)> [a](javascript:alert(3)) [b](https://ok.example/) [c](rel.html) ![d](data:text/html,x)",
        );
        assert!(!page.contains("<script"), "{page}");
        assert!(!page.contains("<img src=x"), "{page}");
        assert!(
            !page.contains("javascript:") && !page.contains("data:text"),
            "{page}"
        );
        assert!(page.contains("&lt;script&gt;") && page.contains("<h1>Hi</h1>"));
        assert!(page.contains("https://ok.example/") && page.contains("rel.html"));
    }

    #[test]
    fn a_package_has_an_index_and_wrong_content_is_refused() {
        let tar = zstd::stream::decode_all(package("n.md", "n", b"# x").expect("md").as_slice())
            .expect("zstd");
        assert_eq!(&tar[..10], b"index.html");
        assert_eq!(&tar[257..262], b"ustar");
        assert!(package("n.png", "n", b"not a png").is_err());
        assert!(package("n.pdf", "n", b"nope").is_err());
        assert!(package("n.txt", "n", &[0xff, 0xfe]).is_err());
        assert!(package("n.exe", "n", b"x").is_err());
        assert!(package("n.md", "n", b"").is_err());
        assert!(matches!(
            package("n.md", "n", &vec![b'a'; MAX_FILE_BYTES + 1]),
            Err(DocError::TooLarge)
        ));
        assert!(package("n.pdf", "n", b"%PDF-1.7 x").is_ok());
    }
}
