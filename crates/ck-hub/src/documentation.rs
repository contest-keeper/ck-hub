//! Contest documents. Uploaded bytes stay in private block storage and become visible only after
//! the Hub verifies their type and computes their hash.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{self, Read};

use ck_protocol::{
    MAX_DOCS_ARCHIVE_BYTES, is_valid_doc_name, is_valid_sha256, is_valid_stick_file_name,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::recordings::{BlobError, Blobs, CHUNK_BYTES, block_id};
use crate::store::StoreError;

pub(crate) const MANIFEST: &str = "docs/docs.json";
const MANIFEST_LIMIT: u64 = 1024 * 1024;
const MAX_CURATED: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    #[default]
    TarZst,
    Pdf,
    Html,
    Text,
}

impl DocKind {
    fn for_filename(filename: &str) -> Option<Self> {
        let lower = filename.to_ascii_lowercase();
        [
            (".tar.zst", Self::TarZst),
            (".pdf", Self::Pdf),
            (".html", Self::Html),
            (".htm", Self::Html),
            (".txt", Self::Text),
            (".md", Self::Text),
        ]
        .into_iter()
        .find_map(|(suffix, kind)| lower.ends_with(suffix).then_some(kind))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct DocFile {
    pub id: String,
    pub name: String,
    pub filename: String,
    #[serde(default)]
    pub kind: DocKind,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    /// One short line for the contestant files list. Optional so older manifests and stored documents still load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl DocFile {
    pub(crate) fn curated_blob(&self) -> String {
        format!("docs/{}", self.filename)
    }

    pub(crate) fn is_curated(&self) -> bool {
        self.version.is_some()
    }
}

#[derive(Deserialize)]
struct Manifest {
    packages: Vec<ManifestEntry>,
}

#[derive(Deserialize)]
struct ManifestEntry {
    #[serde(flatten)]
    file: DocFile,
    blob: String,
}

pub(crate) fn curated(blobs: &dyn Blobs) -> Result<Vec<DocFile>, DocError> {
    let Some(size) = blobs.committed_size(MANIFEST)? else {
        return Ok(Vec::new());
    };
    if size > MANIFEST_LIMIT {
        return Err(DocError::Unavailable);
    }
    let mut bytes = Vec::new();
    blobs
        .open(MANIFEST)?
        .take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err(DocError::Unavailable);
    }
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| DocError::Unavailable)?;
    let mut ids = HashSet::new();
    if manifest.packages.len() > MAX_CURATED
        || manifest.packages.iter().any(|entry| {
            let file = &entry.file;
            // A manifest may only point at a curated archive. Upload IDs use a separate namespace.
            !is_valid_doc_name(&file.id)
                || is_valid_sha256(&file.id)
                || !ids.insert(&file.id)
                || !is_valid_stick_file_name(&file.filename)
                || !file
                    .filename
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'-' | b'_'))
                || !file.filename.ends_with(".tar.zst")
                || file.kind != DocKind::TarZst
                || !(1..=MAX_DOCS_ARCHIVE_BYTES).contains(&file.size)
                || !is_valid_sha256(&file.sha256)
                || !label(&file.name, 100)
                || file.languages.is_empty()
                || file.languages.len() > 8
                || !file
                    .languages
                    .iter()
                    .all(|language| matches!(language.as_str(), "c" | "cpp" | "python3"))
                || !file
                    .version
                    .as_deref()
                    .is_some_and(|version| label(version, 80))
                || !file
                    .license
                    .as_deref()
                    .is_some_and(|license| label(license, 100))
                || !file
                    .attribution
                    .as_deref()
                    .is_some_and(|credit| label(credit, 500))
                || file
                    .description
                    .as_deref()
                    .is_some_and(|text| !label(text, 300))
                || entry.blob != file.curated_blob()
        })
    {
        return Err(DocError::Unavailable);
    }
    Ok(manifest
        .packages
        .into_iter()
        .map(|entry| entry.file)
        .collect())
}

pub(crate) fn label(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

#[derive(Deserialize, Serialize)]
pub(crate) struct DocInput {
    pub filename: String,
    pub size: u64,
    pub blocks: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DocUpload {
    pub file: DocFile,
    pub blocks: Vec<String>,
    /// Unix seconds. A new upload can claim this allowance again after the abandoned one expires.
    pub started: i64,
}

impl DocUpload {
    pub(crate) fn new(input: DocInput, now: OffsetDateTime) -> Result<Self, DocError> {
        if input.size > MAX_DOCS_ARCHIVE_BYTES {
            return Err(DocError::TooLarge);
        }
        let kind = DocKind::for_filename(&input.filename)
            .filter(|_| is_valid_stick_file_name(&input.filename))
            .ok_or(DocError::Type)?;
        if input.size == 0
            || input.blocks.len() as u64 != input.size.div_ceil(CHUNK_BYTES as u64)
            || !input.blocks.iter().all(|sha| is_valid_sha256(sha))
        {
            return Err(DocError::Bad(
                "the document size or block checksums are invalid",
            ));
        }
        // A retry can only reuse the same upload for the exact same name, size and ordered bytes.
        let id =
            ck_crypto::sha256_hex(&serde_json::to_vec(&input).map_err(|_| DocError::Unavailable)?);
        Ok(Self {
            file: DocFile {
                id,
                name: input.filename.clone(),
                filename: input.filename,
                kind,
                size: input.size,
                sha256: String::new(),
                languages: Vec::new(),
                version: None,
                license: None,
                attribution: None,
                description: None,
            },
            blocks: input.blocks,
            started: now.unix_timestamp(),
        })
    }

    pub(crate) fn blob(&self, organization: &str) -> String {
        format!("docs/{organization}/{}/{}", self.file.id, self.started)
    }

    pub fn ready(&self) -> bool {
        !self.file.sha256.is_empty()
    }

    pub(crate) fn expired(&self, now: OffsetDateTime) -> bool {
        !self.ready() && now.unix_timestamp() - self.started >= 24 * 60 * 60
    }

    pub(crate) fn reclaimable(&self, now: OffsetDateTime) -> bool {
        // Allow already-in-flight storage calls to finish before a reservation can be removed.
        self.ready() || now.unix_timestamp() - self.started >= 25 * 60 * 60
    }

    fn size_of(&self, index: u32) -> u64 {
        (self.file.size - u64::from(index) * CHUNK_BYTES as u64).min(CHUNK_BYTES as u64)
    }

    pub(crate) fn stage(
        &self,
        blobs: &dyn Blobs,
        org: &str,
        index: u32,
        bytes: &[u8],
    ) -> Result<(), DocError> {
        if !self.blocks.get(index as usize).is_some_and(|sha| {
            bytes.len() as u64 == self.size_of(index) && ck_crypto::sha256_hex(bytes) == *sha
        }) {
            return Err(DocError::Bad(
                "the block does not match the reserved size and checksum",
            ));
        }
        if !self.ready() {
            blobs.put_block(&self.blob(org), &block_id(index), bytes)?;
        }
        Ok(())
    }

    pub(crate) fn check(&self, blobs: &dyn Blobs, org: &str) -> Result<String, DocError> {
        let blob = self.blob(org);
        if blobs.committed_size(&blob)? != Some(self.file.size) {
            let staged = blobs.staged_blocks(&blob)?;
            let ids: Vec<_> = (0..u32::try_from(self.blocks.len())
                .map_err(|_| DocError::TooLarge)?)
                .map(block_id)
                .collect();
            for (index, id) in (0u32..).zip(&ids) {
                if staged.get(id) != Some(&self.size_of(index)) {
                    // A concurrent completion may already have consumed the staged blocks.
                    if blobs.committed_size(&blob)? == Some(self.file.size) {
                        return verify(blobs.open(&blob)?, &self.file);
                    }
                    return Err(DocError::Incomplete);
                }
            }
            if blobs
                .commit(&blob, &ids, "application/octet-stream")
                .is_err()
                && blobs.committed_size(&blob)? != Some(self.file.size)
            {
                return Err(DocError::Unavailable);
            }
        }
        verify(blobs.open(&blob)?, &self.file)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum DocError {
    Bad(&'static str),
    NotFound,
    Unavailable,
    Type,
    TooLarge,
    Quota,
    Incomplete,
}

impl From<BlobError> for DocError {
    fn from(_: BlobError) -> Self {
        Self::Unavailable
    }
}

impl From<io::Error> for DocError {
    fn from(_: io::Error) -> Self {
        Self::Unavailable
    }
}

impl From<StoreError> for DocError {
    fn from(error: StoreError) -> Self {
        tracing::error!("{error}");
        Self::Unavailable
    }
}

fn verify(reader: impl Read, file: &DocFile) -> Result<String, DocError> {
    let mut reader = HashReader {
        input: reader.take(file.size + 1),
        sha: Sha256::new(),
        total: 0,
    };
    let mut prefix = Vec::new();
    reader.by_ref().take(512).read_to_end(&mut prefix)?;
    let is_pdf = prefix.starts_with(b"%PDF-1.") || prefix.starts_with(b"%PDF-2.");
    let is_zstd = prefix.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]);
    let starter = String::from_utf8_lossy(&prefix);
    let head = starter
        .trim_start_matches('\u{feff}')
        .trim_start()
        .to_ascii_lowercase();
    let is_html = [
        "<!doctype html",
        "<html",
        "<head",
        "<body",
        "<title",
        "<meta",
        "<p>",
        "<!--",
    ]
    .iter()
    .any(|tag| head.starts_with(tag));
    let valid = match file.kind {
        DocKind::Pdf => is_pdf && prefix.get(7).is_some_and(u8::is_ascii_digit),
        DocKind::Html if is_html => plain_text(prefix.as_slice().chain(&mut reader))?,
        DocKind::Text if !is_html && !is_pdf && !is_zstd => {
            plain_text(prefix.as_slice().chain(&mut reader))?
        }
        DocKind::TarZst if is_zstd => tar_header(prefix.as_slice().chain(&mut reader)),
        _ => false,
    };
    if !valid {
        return Err(DocError::Type);
    }
    io::copy(&mut reader, &mut io::sink())?;
    if reader.total != file.size {
        return Err(DocError::Unavailable);
    }
    let mut hex = String::with_capacity(64);
    for byte in reader.sha.finalize() {
        write!(hex, "{byte:02x}").expect("writing to a string");
    }
    Ok(hex)
}

struct HashReader<R> {
    input: R,
    sha: Sha256,
    total: u64,
}

impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.input.read(buf)?;
        self.sha.update(&buf[..n]);
        self.total += n as u64;
        Ok(n)
    }
}

fn plain_text(mut reader: impl Read) -> io::Result<bool> {
    let mut buffer = [0; 8192];
    let mut carry = 0;
    loop {
        let read = reader.read(&mut buffer[carry..])?;
        if read == 0 {
            return Ok(carry == 0);
        }
        let end = carry + read;
        let bytes = &buffer[..end];
        let (valid, incomplete) = match str::from_utf8(bytes) {
            Ok(valid) => (valid, &[][..]),
            Err(error) if error.error_len().is_none() => {
                let (valid, rest) = bytes.split_at(error.valid_up_to());
                (str::from_utf8(valid).expect("checked prefix"), rest)
            }
            Err(_) => return Ok(false),
        };
        if valid
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t' | '\u{c}'))
        {
            return Ok(false);
        }
        carry = incomplete.len();
        buffer.copy_within(end - carry..end, 0);
    }
}

fn tar_header(reader: impl Read) -> bool {
    let Ok(mut decoder) = zstd::stream::read::Decoder::new(reader) else {
        return false;
    };
    // Only classify a bounded header here. The Keeper OS validates all entries before unpacking.
    if decoder.window_log_max(24).is_err() {
        return false;
    }
    let mut header = [0; 512];
    if decoder.read_exact(&mut header).is_err()
        || !matches!(&header[257..263], b"ustar\0" | b"ustar ")
    {
        return false;
    }
    let checksum = str::from_utf8(&header[148..156])
        .ok()
        .and_then(|field| u32::from_str_radix(field.trim_matches([' ', '\0']), 8).ok());
    // The tar checksum treats its own eight bytes as spaces.
    header[148..156].fill(b' ');
    checksum == Some(header.iter().map(|&byte| u32::from(byte)).sum())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zstd_upload_needs_an_actual_tar_header() {
        let compressed = |bytes: &[u8]| zstd::stream::encode_all(bytes, 1).expect("fixture");
        assert!(!tar_header(compressed(b"plain text").as_slice()));
        let mut header = [0; 512];
        header[..3].copy_from_slice(b"doc");
        header[257..263].copy_from_slice(b"ustar\0");
        assert!(!tar_header(compressed(&header).as_slice()));
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum::<u32>() + 8 * 32;
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        assert!(tar_header(compressed(&header).as_slice()));
    }

    fn catalog(extra: &str) -> Result<Vec<DocFile>, DocError> {
        let blobs = crate::MemoryBlobs::default();
        let manifest = format!(
            r#"{{"packages":[{{"id":"guide-1","name":"Guide","version":"1","filename":"guide-1.tar.zst","blob":"docs/guide-1.tar.zst","size":21,"sha256":"{}","languages":["cpp"],"license":"MIT","attribution":"ck"{extra}}}]}}"#,
            "a".repeat(64)
        );
        blobs
            .put_block(MANIFEST, "b", manifest.as_bytes())
            .expect("stage");
        blobs
            .commit(MANIFEST, &["b".into()], "application/json")
            .expect("commit");
        curated(&blobs)
    }

    #[test]
    fn the_description_is_optional_and_bounded() {
        assert_eq!(catalog("").expect("old manifest")[0].description, None);
        let files = catalog(r#","description":"Start here""#).expect("with text");
        assert_eq!(files[0].description.as_deref(), Some("Start here"));
        assert!(catalog(&format!(r#","description":"{}""#, "x".repeat(301))).is_err());
        assert!(catalog(r#","description":"a\nb""#).is_err());
        let old: DocFile = serde_json::from_str(
            r#"{"id":"i","name":"n","filename":"f.txt","size":1,"sha256":"s"}"#,
        )
        .expect("stored without description");
        assert_eq!(old.description, None);
    }
}
