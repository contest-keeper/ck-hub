//! Contest profiles of Keeper Forge, kept for the organization so a team shares them.
//!
//! A profile is the forge's settings JSON, which the Hub keeps as it is once it is valid JSON of a
//! sane size, and an optional wallpaper picture. The picture's bytes are kept in the database row
//! of the profile.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;

use crate::hub::Hub;
use crate::store::{NewProfile, Profile, ProfileSummary, StoreError, Wallpaper};

/// The settings of a contest are a few kilobytes; this leaves room and stops a mistake.
pub const MAX_SETTINGS_BYTES: usize = 256 * 1024;
/// The picture after it is decoded.
pub const MAX_WALLPAPER_BYTES: usize = 5 * 1024 * 1024;
const MAX_ID_LENGTH: usize = 64;
const MAX_NAME_LENGTH: usize = 200;
const MAX_WALLPAPER_NAME_LENGTH: usize = 255;

#[derive(Debug, Deserialize)]
pub struct ProfileInput {
    pub name: String,
    pub settings: serde_json::Value,
    pub wallpaper: Option<WallpaperInput>,
}

#[derive(Debug, Deserialize)]
pub struct WallpaperInput {
    pub name: String,
    pub data_base64: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProfileError {
    /// Something in the request is wrong. Nothing was kept.
    Invalid(String),
    /// The settings or the picture are over the limit.
    TooLarge(String),
    Unavailable,
}

/// The content type of a picture name the Hub accepts, from its extension.
pub(crate) fn content_type(name: &str) -> Option<&'static str> {
    let (_, extension) = name.rsplit_once('.')?;
    match extension.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn check_id(id: &str) -> Result<(), ProfileError> {
    if id.is_empty()
        || id.len() > MAX_ID_LENGTH
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ProfileError::Invalid(format!(
            "A profile ID must be 1 to {MAX_ID_LENGTH} characters: letters, digits, - or _."
        )));
    }
    Ok(())
}

fn check_wallpaper_name(name: &str) -> Result<&'static str, ProfileError> {
    let invalid = |why: &str| Err(ProfileError::Invalid(format!("The wallpaper name {why}.")));
    if name.is_empty() || name.len() > MAX_WALLPAPER_NAME_LENGTH {
        return invalid("is empty or too long");
    }
    if name == "."
        || name == ".."
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        return invalid("must be a plain file name");
    }
    match content_type(name) {
        Some(kind) => Ok(kind),
        None => invalid("must end in .png, .jpg, .jpeg or .webp"),
    }
}

fn looks_like(kind: &str, data: &[u8]) -> bool {
    match kind {
        "image/png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/webp" => looks_like_webp(data),
        _ => data.starts_with(&[0xff, 0xd8, 0xff]),
    }
}

/// A RIFF file holding a whole WEBP picture: the length it declares is there and a picture is in it,
/// either as the first chunk or, after the `VP8X` header of the extended format, directly or in an
/// animation frame (`ANMF`). Nothing is decoded.
fn looks_like_webp(data: &[u8]) -> bool {
    let Some((head, rest)) = data.split_first_chunk::<12>() else {
        return false;
    };
    let declared = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
    let body = usize::try_from(declared)
        .ok()
        .and_then(|length| rest.get(..length.checked_sub(4)?));
    let Some(body) = body else {
        return false;
    };
    if !head.starts_with(b"RIFF") || head[8..] != *b"WEBP" {
        return false;
    }
    let mut chunks = riff_chunks(body);
    match chunks.next() {
        Some((b"VP8 " | b"VP8L", picture)) => !picture.is_empty(),
        Some((b"VP8X", header)) if !header.is_empty() => chunks
            .find(|(name, _)| matches!(*name, b"VP8 " | b"VP8L" | b"ANMF"))
            .is_some_and(|(name, payload)| match name {
                // The picture of a frame follows 16 bytes of position, size and duration.
                b"ANMF" => payload.get(16..).is_some_and(|frame| {
                    riff_chunks(frame)
                        .find(|(name, _)| matches!(*name, b"VP8 " | b"VP8L"))
                        .is_some_and(|(_, picture)| !picture.is_empty())
                }),
                _ => !payload.is_empty(),
            }),
        _ => false,
    }
}

/// The name and payload of each RIFF chunk, up to the end or the first one that does not fit.
fn riff_chunks(mut data: &[u8]) -> impl Iterator<Item = (&[u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let (name, rest) = data.split_first_chunk::<4>()?;
        let (size, rest) = rest.split_first_chunk::<4>()?;
        let size = usize::try_from(u32::from_le_bytes(*size)).ok()?;
        let payload = rest.get(..size)?;
        // A chunk of odd length is followed by one padding byte; without it the file was cut short.
        data = rest.get(size.checked_add(size % 2)?..)?;
        Some((name, payload))
    })
}

fn unavailable(error: &StoreError) -> ProfileError {
    tracing::error!("{error}");
    ProfileError::Unavailable
}

impl Hub {
    pub fn put_profile(
        &self,
        organization: &str,
        id: &str,
        input: ProfileInput,
    ) -> Result<(), ProfileError> {
        self.put_profile_keeping(organization, id, input, true)
    }

    /// `keep_password` false drops the saved Wi-Fi password when none is typed (the page's Remove).
    fn put_profile_keeping(
        &self,
        organization: &str,
        id: &str,
        input: ProfileInput,
        keep_password: bool,
    ) -> Result<(), ProfileError> {
        check_id(id)?;
        let name = input.name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME_LENGTH {
            return Err(ProfileError::Invalid(format!(
                "A profile name must be 1 to {MAX_NAME_LENGTH} characters."
            )));
        }
        let size = serde_json::to_vec(&input.settings).map_or(usize::MAX, |bytes| bytes.len());
        if size > MAX_SETTINGS_BYTES {
            return Err(ProfileError::TooLarge(format!(
                "The settings exceed {} KiB.",
                MAX_SETTINGS_BYTES / 1024
            )));
        }
        let wallpaper = match input.wallpaper {
            None => None,
            Some(picture) => {
                let kind = check_wallpaper_name(&picture.name)?;
                // Four characters carry three bytes, so this stops a huge string before decoding.
                if picture.data_base64.len() > MAX_WALLPAPER_BYTES.div_ceil(3) * 4 {
                    return Err(ProfileError::TooLarge(wallpaper_too_large()));
                }
                let data = STANDARD
                    .decode(picture.data_base64.as_bytes())
                    .map_err(|_| {
                        ProfileError::Invalid("The wallpaper is not valid base64.".to_owned())
                    })?;
                if data.len() > MAX_WALLPAPER_BYTES {
                    return Err(ProfileError::TooLarge(wallpaper_too_large()));
                }
                if !looks_like(kind, &data) {
                    return Err(ProfileError::Invalid(
                        "The content of the wallpaper does not match the picture type in its name."
                            .to_owned(),
                    ));
                }
                Some(Wallpaper {
                    name: picture.name,
                    data,
                })
            }
        };
        let mut settings = input.settings;
        self.seal_wifi_password(organization, id, &mut settings, keep_password)
            .map_err(|e| unavailable(&e))?;
        let profile = NewProfile {
            id: id.to_owned(),
            name: name.to_owned(),
            settings,
            wallpaper,
        };
        self.store
            .put_profile(organization, profile, (self.clock)())
            .map_err(|e| unavailable(&e))
    }

    /// A profile as the Hub page shows it: as kept, so the Wi-Fi password is neither decrypted nor
    /// sent, not even in its encrypted form.
    pub fn profile_view(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<Option<Profile>, StoreError> {
        let mut profile = self.store.profile(organization, id)?;
        if let Some(profile) = &mut profile
            && let Some(wifi) = wifi_of(&mut profile.settings)
        {
            wifi.remove(SEALED);
            wifi.remove("password");
        }
        Ok(profile)
    }

    /// Changes the name and settings of a profile that exists, and keeps its wallpaper, which the
    /// page neither shows nor sends. The Wi-Fi password stays while the network stays the same.
    pub fn edit_profile(
        &self,
        organization: &str,
        id: &str,
        name: &str,
        settings: serde_json::Value,
        clear_wifi_password: bool,
    ) -> Result<(), ProfileError> {
        let wallpaper = self
            .store
            .profile_wallpaper(organization, id)
            .map_err(|e| unavailable(&e))?
            .map(|w| WallpaperInput {
                name: w.name,
                data_base64: STANDARD.encode(w.data),
            });
        if self
            .store
            .profile(organization, id)
            .map_err(|e| unavailable(&e))?
            .is_none()
        {
            return Err(ProfileError::Invalid(
                "The profile was not found.".to_owned(),
            ));
        }
        if !settings.is_object() {
            return Err(ProfileError::Invalid(
                "The settings must be an object.".to_owned(),
            ));
        }
        // Forge checks these before it uploads; an edit made here must not get past that.
        let sites = settings.get("allowed_domains").and_then(|v| v.as_array());
        for site in sites.into_iter().flatten() {
            if !site.as_str().is_some_and(is_valid_domain) {
                return Err(ProfileError::Invalid(format!(
                    "{site} is not a site name like example.org or .example.org"
                )));
            }
        }
        // Same rules as ck-protocol: a language code is 2 or 3 lowercase letters, and a bookmark is
        // http(s) or a document under /opt/ck-docs, so a settings file the stick refuses is not saved.
        if let Some(language) = settings.get("language")
            && !language.as_str().is_some_and(|l| {
                matches!(l.len(), 2 | 3) && l.bytes().all(|b| b.is_ascii_lowercase())
            })
        {
            return Err(ProfileError::Invalid(
                "The language must be a code of 2 or 3 lowercase letters, like cpp.".to_owned(),
            ));
        }
        let bookmarks = settings
            .pointer("/branding/bookmarks")
            .and_then(|v| v.as_array());
        for bookmark in bookmarks.into_iter().flatten() {
            if !bookmark
                .get("url")
                .and_then(|u| u.as_str())
                .is_some_and(ck_protocol::is_valid_bookmark_url)
            {
                return Err(ProfileError::Invalid(
                    "A bookmark address must start with http://, https:// or file:///opt/ck-docs/."
                        .to_owned(),
                ));
            }
        }
        self.put_profile_keeping(
            organization,
            id,
            ProfileInput {
                name: name.to_owned(),
                settings,
                wallpaper,
            },
            !clear_wifi_password,
        )
    }

    /// Whether the profile has a saved Wi-Fi password, for the page's Change and Remove. Never the password.
    pub fn wifi_password_saved(&self, organization: &str, id: &str) -> Result<bool, StoreError> {
        Ok(self
            .store
            .profile(organization, id)?
            .and_then(|mut p| wifi_of(&mut p.settings).map(|w| w.contains_key(SEALED)))
            .unwrap_or(false))
    }

    pub fn profiles(&self, organization: &str) -> Result<Vec<ProfileSummary>, StoreError> {
        self.store.profiles(organization)
    }

    /// The profile as an admin's Forge needs it: the Wi-Fi password is decrypted, and only here.
    pub fn profile(&self, organization: &str, id: &str) -> Result<Option<Profile>, StoreError> {
        let mut profile = self.store.profile(organization, id)?;
        if let Some(profile) = &mut profile
            && let Some(wifi) = wifi_of(&mut profile.settings)
            && let Some(sealed) = wifi.remove(SEALED)
        {
            let plain = sealed
                .as_str()
                .zip(self.secrets.as_ref())
                .and_then(|(sealed, key)| key.open(&aad(organization, id), sealed));
            if let Some(plain) = plain {
                wifi.insert("password".to_owned(), plain.into());
            }
        }
        Ok(profile)
    }

    /// Replaces a typed Wi-Fi password in `settings` by its encrypted form. Without a typed one the
    /// earlier password stays while the network is the same one. Without a key nothing is kept, so
    /// a password is never stored in the clear.
    fn seal_wifi_password(
        &self,
        organization: &str,
        id: &str,
        settings: &mut serde_json::Value,
        keep_password: bool,
    ) -> Result<(), StoreError> {
        let Some(wifi) = wifi_of(settings) else {
            return Ok(());
        };
        wifi.remove(SEALED);
        let typed = wifi
            .remove("password")
            .and_then(|v| v.as_str().map(str::to_owned))
            .filter(|p| !p.is_empty());
        let Some(key) = &self.secrets else {
            return Ok(());
        };
        let aad = aad(organization, id);
        let sealed = if let Some(plain) = typed {
            key.seal(&aad, &plain)
        } else if !keep_password {
            None
        } else {
            let ssid = wifi.get("ssid").cloned();
            // A failed read stops the save: going on would lose the password kept so far.
            self.store
                .profile(organization, id)?
                .and_then(|mut earlier| {
                    let old = wifi_of(&mut earlier.settings)?;
                    if old.get("ssid") != ssid.as_ref() {
                        return None;
                    }
                    old.get(SEALED)?.as_str().map(str::to_owned)
                })
        };
        if let Some(sealed) = sealed {
            wifi.insert(SEALED.to_owned(), sealed.into());
        }
        Ok(())
    }

    pub fn profile_wallpaper(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<Option<Wallpaper>, StoreError> {
        self.store.profile_wallpaper(organization, id)
    }

    /// Deletes the profile with its wallpaper and sealed Wi-Fi password (both in its documents).
    /// Sticks hold their own copy of the settings, so only contests refer to a profile.
    pub fn delete_profile(
        &self,
        organization: &str,
        id: &str,
        force: bool,
    ) -> Result<ProfileDeletion, StoreError> {
        if self.store.profile(organization, id)?.is_none() {
            return Ok(ProfileDeletion::Missing);
        }
        let users: Vec<_> = self
            .store
            .contests(organization)?
            .into_iter()
            .filter(|c| c.default_profile_id.as_deref() == Some(id))
            .collect();
        // Guard: a contest whose default profile is gone cannot be saved again, so the admin
        // must agree to take the profile off those contests.
        if !users.is_empty() && !force {
            return Ok(ProfileDeletion::InUse(
                users.into_iter().map(|c| c.name).collect(),
            ));
        }
        for mut contest in users {
            contest.default_profile_id = None;
            self.store.put_contest(organization, &contest)?;
        }
        let deleted = self.store.delete_profile(organization, id)?;
        self.views_changed(organization);
        Ok(if deleted {
            ProfileDeletion::Deleted
        } else {
            ProfileDeletion::Missing
        })
    }
}

/// What a profile deletion did.
#[derive(Debug, PartialEq, Eq)]
pub enum ProfileDeletion {
    Deleted,
    Missing,
    /// Not deleted: the default profile of these contests.
    InUse(Vec<String>),
}

const SEALED: &str = "password_enc";

fn aad(organization: &str, id: &str) -> String {
    format!("{organization}/{id}")
}

fn wifi_of(
    settings: &mut serde_json::Value,
) -> Option<&mut serde_json::Map<String, serde_json::Value>> {
    settings.get_mut("wifi")?.as_object_mut()
}

fn wallpaper_too_large() -> String {
    format!(
        "The wallpaper exceeds {} MB.",
        MAX_WALLPAPER_BYTES / (1024 * 1024)
    )
}
/// The same rule as Forge's check (ck-protocol `is_valid_domain`, not in the revision pinned here):
/// at least two parts of ASCII letters, digits and `-`, 63 characters each at most, 253 in all,
/// with an optional leading dot.
fn is_valid_domain(domain: &str) -> bool {
    let name = domain.strip_prefix('.').unwrap_or(domain);
    let parts: Vec<&str> = name.split('.').collect();
    parts.len() >= 2
        && name.len() <= 253
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}
