//! Accounts, sessions, mailed tokens, organizations, members and invitations. All of it lives in
//! the shared partition ([`GLOBAL`]), so a batch keeps "one email, one account" and "one slug,
//! one organization" true.

use azure_data_cosmos::TransactionalBatch;
use azure_data_cosmos::options::{BatchDeleteOptions, BatchReplaceOptions, Precondition};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::docs::{GLOBAL, new_id};
use super::{CosmosStore, failed, from_micros, micros};
use crate::store::{
    Invitation, Member, Membership, NewUser, Organization, Removal, Role, RoleChange, StoreError,
    TokenPurpose, User,
};

#[derive(Serialize, Deserialize)]
struct UserDoc {
    id: String,
    pk: String,
    kind: String,
    user_id: String,
    email: String,
    password_hash: String,
    verified_us: Option<i64>,
    created_us: i64,
    staff: bool,
    // Missing in accounts made before approval existed: those stay able to log in.
    #[serde(default)]
    pending: bool,
    #[serde(default)]
    totp: Option<String>,
}

/// Id `email:<lower case address>`: its existence is what keeps an address to one account.
#[derive(Serialize, Deserialize)]
struct EmailDoc {
    id: String,
    pk: String,
    kind: String,
    user_id: String,
}

#[derive(Serialize, Deserialize)]
struct OrgDoc {
    id: String,
    pk: String,
    kind: String,
    org_id: String,
    slug: String,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data_key: Option<crate::OrganizationDataKey>,
}

/// Id `slug:<slug>`: its existence keeps a slug to one organization.
#[derive(Serialize, Deserialize)]
struct SlugDoc {
    id: String,
    pk: String,
    kind: String,
    org_id: String,
}

/// Id `mem:<organization>:<user>`.
#[derive(Serialize, Deserialize)]
struct MemberDoc {
    id: String,
    pk: String,
    kind: String,
    org_id: String,
    user_id: String,
    role: String,
}

/// Id `guard:<organization>`. Removing a member or lowering a role bumps it, with an `ETag` check, so two owners
/// leaving at once cannot both pass the "someone must stay owner" check.
#[derive(Serialize, Deserialize)]
struct GuardDoc {
    id: String,
    pk: String,
    kind: String,
    changes: u64,
}

#[derive(Serialize, Deserialize)]
struct SessionDoc {
    id: String,
    pk: String,
    kind: String,
    user_id: String,
    expires_us: i64,
}

/// Id `tok:<hash>`.
#[derive(Serialize, Deserialize)]
struct TokenDoc {
    id: String,
    pk: String,
    kind: String,
    user_id: String,
    purpose: String,
    expires_us: i64,
}

/// Id `tokof:<user>:<purpose>`: which token is the account's current one of that purpose.
#[derive(Serialize, Deserialize)]
struct TokenOfDoc {
    id: String,
    pk: String,
    kind: String,
    hash: String,
}

#[derive(Serialize, Deserialize)]
struct InvitationDoc {
    id: String,
    pk: String,
    kind: String,
    invitation_id: String,
    org_id: String,
    email: String,
    email_lower: String,
    role: String,
    token_hash: String,
    invited_by: Option<String>,
    expires_us: i64,
}

fn lower(email: &str) -> String {
    email.to_ascii_lowercase()
}

/// The id of the document that claims an address: `email:` and the address in lower case, with
/// the characters Cosmos refuses in an id written as `%XX` (see `id_part`).
fn email_id(email: &str) -> String {
    super::hashed_id("email", &lower(email), "")
}

/// The id an address had before the characters Cosmos refuses were escaped (`email:` and the
/// address as it is), when that differs from [`email_id`] and Cosmos could have stored it. That is
/// only an address with a literal `%` and two hexadecimal digits, such as `a%2Fb@x.org`: any
/// other address either has the same id or could never be stored.
fn legacy_email_id(email: &str) -> Option<String> {
    let raw = format!("email:{}", lower(email));
    let storable = !raw
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '?' | '#' | '\t' | '\n' | '\r'));
    (storable && raw != email_id(email)).then_some(raw)
}

fn user_from(doc: UserDoc) -> Result<User, StoreError> {
    Ok(User {
        id: doc.user_id,
        email: doc.email,
        password_hash: doc.password_hash,
        email_verified_at: doc.verified_us.map(from_micros).transpose()?,
        created_at: from_micros(doc.created_us)?,
        is_platform_staff: doc.staff,
        pending: doc.pending,
        totp: doc.totp,
    })
}

fn organization_from(doc: OrgDoc) -> Organization {
    Organization {
        id: doc.org_id,
        slug: doc.slug,
        name: doc.name,
    }
}

/// A batch that bumps the organization's guard document, with an `ETag` check when it exists, so
/// two writers that both passed the "someone must stay owner" check cannot both commit.
fn guard_batch(
    guard_id: &str,
    guard: Option<(GuardDoc, azure_core::http::Etag)>,
) -> Result<TransactionalBatch, StoreError> {
    let next = GuardDoc {
        id: guard_id.to_owned(),
        pk: GLOBAL.to_owned(),
        kind: "guard".to_owned(),
        changes: guard.as_ref().map_or(0, |(doc, _)| doc.changes) + 1,
    };
    let batch = TransactionalBatch::new(GLOBAL.to_owned());
    match guard {
        Some((_, etag)) => batch.replace_item(
            guard_id.to_owned(),
            &next,
            Some(BatchReplaceOptions::default().with_precondition(Precondition::if_match(etag))),
        ),
        None => batch.create_item(&next),
    }
    .map_err(failed)
}

fn role_of(text: &str) -> Result<Role, StoreError> {
    Role::parse(text).ok_or_else(|| failed(format!("unknown role {text:?} in the store")))
}

fn invitation_from(doc: InvitationDoc) -> Result<Invitation, StoreError> {
    Ok(Invitation {
        id: doc.invitation_id,
        organization_id: doc.org_id,
        email: doc.email,
        role: role_of(&doc.role)?,
        invited_by: doc.invited_by,
        expires_at: from_micros(doc.expires_us)?,
    })
}

fn user_key(id: &str) -> String {
    format!("user:{id}")
}

impl CosmosStore {
    pub(super) fn x_create_user(&self, user: NewUser) -> Result<Option<User>, StoreError> {
        let user_id = new_id();
        let doc = UserDoc {
            id: user_key(&user_id),
            pk: GLOBAL.to_owned(),
            kind: "user".to_owned(),
            user_id: user_id.clone(),
            email: user.email.clone(),
            password_hash: user.password_hash,
            verified_us: user.email_verified_at.map(micros),
            created_us: micros(user.created_at),
            staff: false,
            pending: user.pending,
            totp: None,
        };
        let email = EmailDoc {
            id: email_id(&user.email),
            pk: GLOBAL.to_owned(),
            kind: "email".to_owned(),
            user_id,
        };
        // An address claimed under its legacy id is taken, though the escaped id is free.
        if let Some(legacy) = legacy_email_id(&user.email)
            && self.read::<EmailDoc>(GLOBAL, &legacy)?.is_some()
        {
            return Ok(None);
        }
        // The email document is created first and with the account in one batch: when the address
        // is taken, nothing of the account is kept.
        let batch = TransactionalBatch::new(GLOBAL.to_owned())
            .create_item(&email)
            .and_then(|batch| batch.create_item(&doc))
            .map_err(failed)?;
        if self.commit(batch)? {
            return Ok(Some(user_from(doc)?));
        }
        // Either the address is taken (the answer), or the batch failed for another reason.
        if self.read::<EmailDoc>(GLOBAL, &email.id)?.is_some() {
            Ok(None)
        } else {
            Err(failed("the account could not be created"))
        }
    }

    /// The document that claims `email` and its id: under the escaped id, or else under the legacy
    /// one an older version wrote.
    fn email_claim(&self, email: &str) -> Result<Option<(EmailDoc, String)>, StoreError> {
        let id = email_id(email);
        if let Some((doc, _)) = self.read::<EmailDoc>(GLOBAL, &id)? {
            return Ok(Some((doc, id)));
        }
        let Some(legacy) = legacy_email_id(email) else {
            return Ok(None);
        };
        Ok(self
            .read::<EmailDoc>(GLOBAL, &legacy)?
            .map(|(doc, _)| (doc, legacy)))
    }

    pub(super) fn x_user_by_email(&self, email: &str) -> Result<Option<User>, StoreError> {
        let Some((found, _)) = self.email_claim(email)? else {
            return Ok(None);
        };
        self.x_user(&found.user_id)
    }

    pub(super) fn x_user(&self, id: &str) -> Result<Option<User>, StoreError> {
        self.read::<UserDoc>(GLOBAL, &user_key(id))?
            .map(|(doc, _)| user_from(doc))
            .transpose()
    }

    pub(super) fn x_create_organization(
        &self,
        slug: &str,
        name: &str,
        data_key: Option<&crate::OrganizationDataKey>,
    ) -> Result<Option<Organization>, StoreError> {
        let org_id = new_id();
        let org = OrgDoc {
            id: format!("org:{org_id}"),
            pk: GLOBAL.to_owned(),
            kind: "org".to_owned(),
            org_id: org_id.clone(),
            slug: slug.to_owned(),
            name: name.to_owned(),
            data_key: data_key.cloned(),
        };
        let claim = SlugDoc {
            id: format!("slug:{slug}"),
            pk: GLOBAL.to_owned(),
            kind: "slug".to_owned(),
            org_id,
        };
        let batch = TransactionalBatch::new(GLOBAL.to_owned())
            .create_item(&claim)
            .and_then(|batch| batch.create_item(&org))
            .map_err(failed)?;
        if self.commit(batch)? {
            return Ok(Some(organization_from(org)));
        }
        if self.read::<SlugDoc>(GLOBAL, &claim.id)?.is_some() {
            Ok(None)
        } else {
            Err(failed("the organization could not be created"))
        }
    }

    pub(super) fn x_organization_data_key(
        &self,
        organization: &str,
    ) -> Result<Option<crate::OrganizationDataKey>, StoreError> {
        Ok(self
            .read::<OrgDoc>(GLOBAL, &format!("org:{organization}"))?
            .and_then(|(doc, _)| doc.data_key))
    }

    pub(super) fn x_set_organization_data_key_if_missing(
        &self,
        organization: &str,
        key: &crate::OrganizationDataKey,
    ) -> Result<crate::OrganizationDataKey, StoreError> {
        self.update_doc::<OrgDoc, _>(GLOBAL, &format!("org:{organization}"), |doc| {
            doc.data_key.get_or_insert_with(|| key.clone()).clone()
        })?
        .ok_or_else(|| failed("the organization no longer exists"))
    }

    pub(super) fn x_ensure_organization(
        &self,
        slug: &str,
        name: &str,
    ) -> Result<Organization, StoreError> {
        if let Some(found) = self.x_organization_by_slug(slug)? {
            return Ok(found);
        }
        // Another writer may have made it between the two steps.
        match self.x_create_organization(slug, name, None)? {
            Some(made) => Ok(made),
            None => self
                .x_organization_by_slug(slug)?
                .ok_or_else(|| failed("an organization vanished")),
        }
    }

    pub(super) fn x_organization_by_slug(
        &self,
        slug: &str,
    ) -> Result<Option<Organization>, StoreError> {
        let Some((claim, _)) = self.read::<SlugDoc>(GLOBAL, &format!("slug:{slug}"))? else {
            return Ok(None);
        };
        Ok(self
            .read::<OrgDoc>(GLOBAL, &format!("org:{}", claim.org_id))?
            .map(|(doc, _)| organization_from(doc)))
    }

    pub(super) fn x_add_member(
        &self,
        organization_id: &str,
        user_id: &str,
        role: Role,
    ) -> Result<bool, StoreError> {
        self.create_doc(
            GLOBAL,
            &format!("mem:{organization_id}:{user_id}"),
            &MemberDoc {
                id: format!("mem:{organization_id}:{user_id}"),
                pk: GLOBAL.to_owned(),
                kind: "mem".to_owned(),
                org_id: organization_id.to_owned(),
                user_id: user_id.to_owned(),
                role: role.as_str().to_owned(),
            },
        )
    }

    pub(super) fn x_membership(
        &self,
        organization_id: &str,
        user_id: &str,
    ) -> Result<Option<Role>, StoreError> {
        self.read::<MemberDoc>(GLOBAL, &format!("mem:{organization_id}:{user_id}"))?
            .map(|(doc, _)| role_of(&doc.role))
            .transpose()
    }

    pub(super) fn x_memberships(&self, user_id: &str) -> Result<Vec<Membership>, StoreError> {
        let docs: Vec<MemberDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'mem' AND c.user_id = @user",
            &[("@user", user_id.into())],
        )?;
        let mut found = Vec::new();
        for doc in docs {
            if let Some((org, _)) = self.read::<OrgDoc>(GLOBAL, &format!("org:{}", doc.org_id))? {
                found.push(Membership {
                    organization: organization_from(org),
                    role: role_of(&doc.role)?,
                });
            }
        }
        found.sort_by(|a, b| a.organization.slug.cmp(&b.organization.slug));
        Ok(found)
    }

    pub(super) fn x_create_session(
        &self,
        token_hash: &str,
        user_id: &str,
        expires_at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let id = format!("sess:{token_hash}");
        self.upsert_doc(
            GLOBAL,
            &id,
            &SessionDoc {
                id: id.clone(),
                pk: GLOBAL.to_owned(),
                kind: "sess".to_owned(),
                user_id: user_id.to_owned(),
                expires_us: micros(expires_at),
            },
        )
    }

    pub(super) fn x_session(
        &self,
        token_hash: &str,
    ) -> Result<Option<(String, OffsetDateTime)>, StoreError> {
        self.read::<SessionDoc>(GLOBAL, &format!("sess:{token_hash}"))?
            .map(|(doc, _)| Ok((doc.user_id, from_micros(doc.expires_us)?)))
            .transpose()
    }

    pub(super) fn x_delete_session(&self, token_hash: &str) -> Result<(), StoreError> {
        self.delete_doc(GLOBAL, &format!("sess:{token_hash}"))
            .map(|_| ())
    }

    pub(super) fn x_delete_expired_sessions(&self, now: OffsetDateTime) -> Result<(), StoreError> {
        let ended: Vec<SessionDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'sess' AND c.expires_us <= @now",
            &[("@now", micros(now).into())],
        )?;
        for session in ended {
            self.delete_doc(GLOBAL, &session.id)?;
        }
        Ok(())
    }

    pub(super) fn x_mark_email_verified(
        &self,
        user_id: &str,
        at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.update_doc::<UserDoc, _>(GLOBAL, &user_key(user_id), |user| {
            user.verified_us.get_or_insert(micros(at));
        })
        .map(|_| ())
    }

    pub(super) fn x_set_password_hash(
        &self,
        user_id: &str,
        password_hash: &str,
    ) -> Result<(), StoreError> {
        self.update_doc::<UserDoc, _>(GLOBAL, &user_key(user_id), |user| {
            password_hash.clone_into(&mut user.password_hash);
        })
        .map(|_| ())
    }

    pub(super) fn x_delete_sessions_of(&self, user_id: &str) -> Result<(), StoreError> {
        let own: Vec<SessionDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'sess' AND c.user_id = @user",
            &[("@user", user_id.into())],
        )?;
        for session in own {
            self.delete_doc(GLOBAL, &session.id)?;
        }
        Ok(())
    }

    pub(super) fn x_put_email_token(
        &self,
        token_hash: &str,
        user_id: &str,
        purpose: TokenPurpose,
        expires_at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let current = format!("tokof:{user_id}:{}", purpose.as_str());
        // A new token replaces the account's earlier one of the same purpose. Two requests at the
        // same moment can leave the older token valid until it ends: it was mailed to the owner of
        // the address either way.
        if let Some((old, _)) = self.read::<TokenOfDoc>(GLOBAL, &current)? {
            self.delete_doc(GLOBAL, &format!("tok:{}", old.hash))?;
        }
        let id = format!("tok:{token_hash}");
        self.upsert_doc(
            GLOBAL,
            &id,
            &TokenDoc {
                id: id.clone(),
                pk: GLOBAL.to_owned(),
                kind: "tok".to_owned(),
                user_id: user_id.to_owned(),
                purpose: purpose.as_str().to_owned(),
                expires_us: micros(expires_at),
            },
        )?;
        self.upsert_doc(
            GLOBAL,
            &current,
            &TokenOfDoc {
                id: current.clone(),
                pk: GLOBAL.to_owned(),
                kind: "tokof".to_owned(),
                hash: token_hash.to_owned(),
            },
        )
    }

    pub(super) fn x_take_email_token(
        &self,
        token_hash: &str,
        purpose: TokenPurpose,
        now: OffsetDateTime,
    ) -> Result<Option<String>, StoreError> {
        let id = format!("tok:{token_hash}");
        let Some((token, _)) = self.read::<TokenDoc>(GLOBAL, &id)? else {
            return Ok(None);
        };
        // A token of another purpose is left alone.
        if token.purpose != purpose.as_str() {
            return Ok(None);
        }
        // Whoever deletes it first used it; the other one finds nothing.
        if !self.delete_doc(GLOBAL, &id)? {
            return Ok(None);
        }
        Ok((from_micros(token.expires_us)? > now).then_some(token.user_id))
    }

    pub(super) fn x_delete_expired_email_tokens(
        &self,
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let ended: Vec<TokenDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'tok' AND c.expires_us <= @now",
            &[("@now", micros(now).into())],
        )?;
        for token in ended {
            self.delete_doc(GLOBAL, &token.id)?;
        }
        Ok(())
    }

    pub(super) fn x_delete_unverified_users_before(
        &self,
        before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let stale: Vec<UserDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'user' AND IS_NULL(c.verified_us) \
             AND c.created_us < @before",
            &[("@before", micros(before).into())],
        )?;
        for user in stale {
            self.delete_user_if(&user, |now| now.verified_us.is_none())?;
        }
        Ok(())
    }

    /// Accounts still waiting for approval since before `before`, which nobody asked for: no
    /// membership and no open invitation. A bound on how long a sign-up nobody approved is kept.
    pub(super) fn x_delete_stale_pending_users_before(
        &self,
        before: OffsetDateTime,
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let stale: Vec<UserDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'user' AND c.pending = true AND c.staff = false \
             AND c.created_us < @before",
            &[("@before", micros(before).into())],
        )?;
        for user in stale {
            // An account that got an invitation or a membership can log in, so it is kept.
            if !self.x_open_invitations_for(&user.email, now)?.is_empty()
                || !self.x_memberships(&user.user_id)?.is_empty()
            {
                continue;
            }
            self.delete_user_if(&user, |now| now.pending && !now.staff)?;
        }
        Ok(())
    }

    /// Removes an account with its address claim, tokens and sessions, unless `still` says the
    /// account changed since it was queried.
    fn delete_user_if(
        &self,
        user: &UserDoc,
        still: impl Fn(&UserDoc) -> bool,
    ) -> Result<(), StoreError> {
        // Read again and deleted only as read: an address confirmed or approved since the query
        // keeps its account. The account and its address go in one batch, so no address stays taken.
        let Some((now, etag)) = self.read::<UserDoc>(GLOBAL, &user.id)? else {
            return Ok(());
        };
        if !still(&now) {
            return Ok(());
        }
        let unchanged =
            BatchDeleteOptions::default().with_precondition(Precondition::if_match(etag));
        let mut batch = TransactionalBatch::new(GLOBAL.to_owned())
            .delete_item(user.id.clone(), Some(unchanged));
        // Everything that must not outlive the account goes in the same batch, so a failure
        // leaves the account to be found again. Sessions need no such care: an unconfirmed or
        // unapproved account cannot sign in, and a session ends by itself.
        if let Some((_, email)) = self.email_claim(&user.email)? {
            batch = batch.delete_item(email, None);
        }
        let tokens: Vec<TokenDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'tok' AND c.user_id = @user",
            &[("@user", user.user_id.as_str().into())],
        )?;
        for token in tokens {
            batch = batch.delete_item(token.id, None);
        }
        for purpose in [TokenPurpose::Verify, TokenPurpose::Reset] {
            let current = format!("tokof:{}:{}", user.user_id, purpose.as_str());
            if self.read::<TokenOfDoc>(GLOBAL, &current)?.is_some() {
                batch = batch.delete_item(current, None);
            }
        }
        if self.commit(batch)? {
            self.x_delete_sessions_of(&user.user_id)?;
        }
        Ok(())
    }

    pub(super) fn x_put_invitation(
        &self,
        organization_id: &str,
        email: &str,
        role: Role,
        token_hash: &str,
        invited_by: Option<&str>,
        expires_at: OffsetDateTime,
    ) -> Result<Invitation, StoreError> {
        // The open invitation for the same address is replaced.
        let open: Vec<InvitationDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'inv' AND c.org_id = @org AND c.email_lower = @email",
            &[
                ("@org", organization_id.into()),
                ("@email", lower(email).into()),
            ],
        )?;
        for old in open {
            self.delete_doc(GLOBAL, &old.id)?;
        }
        let invitation_id = new_id();
        let doc = InvitationDoc {
            id: format!("inv:{invitation_id}"),
            pk: GLOBAL.to_owned(),
            kind: "inv".to_owned(),
            invitation_id,
            org_id: organization_id.to_owned(),
            email: email.to_owned(),
            email_lower: lower(email),
            role: role.as_str().to_owned(),
            token_hash: token_hash.to_owned(),
            invited_by: invited_by.map(str::to_owned),
            expires_us: micros(expires_at),
        };
        self.upsert_doc(GLOBAL, &doc.id, &doc)?;
        invitation_from(doc)
    }

    fn invitation_with_token(&self, token_hash: &str) -> Result<Option<InvitationDoc>, StoreError> {
        Ok(self
            .query_docs::<InvitationDoc>(
                GLOBAL,
                "SELECT * FROM c WHERE c.kind = 'inv' AND c.token_hash = @hash",
                &[("@hash", token_hash.into())],
            )?
            .into_iter()
            .next())
    }

    pub(super) fn x_invitation_for_token(
        &self,
        token_hash: &str,
    ) -> Result<Option<Invitation>, StoreError> {
        self.invitation_with_token(token_hash)?
            .map(invitation_from)
            .transpose()
    }

    pub(super) fn x_take_invitation(
        &self,
        token_hash: &str,
        now: OffsetDateTime,
    ) -> Result<Option<Invitation>, StoreError> {
        let Some(doc) = self.invitation_with_token(token_hash)? else {
            return Ok(None);
        };
        // Whoever deletes it first used it; the other one finds nothing.
        if !self.delete_doc(GLOBAL, &doc.id)? {
            return Ok(None);
        }
        let invitation = invitation_from(doc)?;
        Ok((invitation.expires_at > now).then_some(invitation))
    }

    pub(super) fn x_invitations_of(
        &self,
        organization_id: &str,
    ) -> Result<Vec<Invitation>, StoreError> {
        let mut open: Vec<InvitationDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'inv' AND c.org_id = @org",
            &[("@org", organization_id.into())],
        )?;
        open.sort_by(|a, b| a.email_lower.cmp(&b.email_lower));
        open.into_iter().map(invitation_from).collect()
    }

    pub(super) fn x_delete_invitation(
        &self,
        organization_id: &str,
        id: &str,
    ) -> Result<bool, StoreError> {
        // The organization is read from the document first: another organization's invitation
        // with this id must not be touched.
        match self.read::<InvitationDoc>(GLOBAL, &super::hashed_id("inv", id, ""))? {
            Some((doc, _)) if doc.org_id == organization_id => self.delete_doc(GLOBAL, &doc.id),
            _ => Ok(false),
        }
    }

    pub(super) fn x_delete_expired_invitations(
        &self,
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let ended: Vec<InvitationDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'inv' AND c.expires_us <= @now",
            &[("@now", micros(now).into())],
        )?;
        for invitation in ended {
            self.delete_doc(GLOBAL, &invitation.id)?;
        }
        Ok(())
    }

    pub(super) fn x_members_of(&self, organization_id: &str) -> Result<Vec<Member>, StoreError> {
        let docs: Vec<MemberDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'mem' AND c.org_id = @org",
            &[("@org", organization_id.into())],
        )?;
        let mut found = Vec::new();
        for doc in docs {
            if let Some(user) = self.x_user(&doc.user_id)? {
                found.push(Member {
                    user_id: doc.user_id,
                    email: user.email,
                    role: role_of(&doc.role)?,
                });
            }
        }
        found.sort_by_key(|member| member.email.to_lowercase());
        Ok(found)
    }

    pub(super) fn x_remove_member(
        &self,
        organization_id: &str,
        user_id: &str,
    ) -> Result<Removal, StoreError> {
        let guard_id = format!("guard:{organization_id}");
        let member_id = format!("mem:{organization_id}:{user_id}");
        for _ in 0..super::ATTEMPTS {
            let guard = self.read::<GuardDoc>(GLOBAL, &guard_id)?;
            let members: Vec<MemberDoc> = self.query_docs(
                GLOBAL,
                "SELECT * FROM c WHERE c.kind = 'mem' AND c.org_id = @org",
                &[("@org", organization_id.into())],
            )?;
            let owners = members.iter().filter(|m| m.role == "owner").count();
            let Some(member) = members.iter().find(|m| m.user_id == user_id) else {
                return Ok(Removal::NotMember);
            };
            // The last owner stays: an organization with nobody who can manage it cannot be
            // repaired from inside.
            if member.role == "owner" && owners <= 1 {
                return Ok(Removal::LastOwner);
            }
            let mut batch = guard_batch(&guard_id, guard)?;
            batch = batch.delete_item(member_id.clone(), None);
            if self.commit(batch)? {
                return Ok(Removal::Removed);
            }
        }
        Err(failed(
            "a member could not be removed: too many writers at once",
        ))
    }

    pub(super) fn x_set_member_role(
        &self,
        organization_id: &str,
        user_id: &str,
        role: Role,
    ) -> Result<RoleChange, StoreError> {
        let guard_id = format!("guard:{organization_id}");
        let member_id = format!("mem:{organization_id}:{user_id}");
        for _ in 0..super::ATTEMPTS {
            let guard = self.read::<GuardDoc>(GLOBAL, &guard_id)?;
            let members: Vec<MemberDoc> = self.query_docs(
                GLOBAL,
                "SELECT * FROM c WHERE c.kind = 'mem' AND c.org_id = @org",
                &[("@org", organization_id.into())],
            )?;
            let owners = members.iter().filter(|m| m.role == "owner").count();
            let Some(member) = members.into_iter().find(|m| m.user_id == user_id) else {
                return Ok(RoleChange::NotMember);
            };
            // See `x_remove_member`: the last owner stays.
            if member.role == "owner" && role != Role::Owner && owners <= 1 {
                return Ok(RoleChange::LastOwner);
            }
            let mut batch = guard_batch(&guard_id, guard)?;
            let changed = MemberDoc {
                role: role.as_str().to_owned(),
                ..member
            };
            batch = batch
                .replace_item(member_id.clone(), &changed, None)
                .map_err(failed)?;
            if self.commit(batch)? {
                return Ok(RoleChange::Changed);
            }
        }
        Err(failed(
            "a member's role could not be changed: too many writers at once",
        ))
    }

    pub(super) fn x_approve_user(&self, user_id: &str) -> Result<(), StoreError> {
        self.update_doc::<UserDoc, _>(GLOBAL, &user_key(user_id), |user| user.pending = false)
            .map(|_| ())
    }

    pub(super) fn x_set_totp(&self, user_id: &str, sealed: Option<&str>) -> Result<(), StoreError> {
        self.update_doc::<UserDoc, _>(GLOBAL, &user_key(user_id), |user| {
            user.totp = sealed.map(str::to_owned);
        })
        .map(|_| ())
    }

    pub(super) fn x_pending_users(&self) -> Result<Vec<User>, StoreError> {
        let mut waiting: Vec<UserDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'user' AND c.pending = true",
            &[],
        )?;
        waiting.retain(|user| user.verified_us.is_some());
        waiting.sort_by_key(|user| lower(&user.email));
        waiting.into_iter().map(user_from).collect()
    }

    pub(super) fn x_open_invitations_for(
        &self,
        email: &str,
        now: OffsetDateTime,
    ) -> Result<Vec<Invitation>, StoreError> {
        let open: Vec<InvitationDoc> = self.query_docs(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'inv' AND c.email_lower = @email AND c.expires_us > @now",
            &[("@email", lower(email).into()), ("@now", micros(now).into())],
        )?;
        open.into_iter().map(invitation_from).collect()
    }

    pub(super) fn x_set_staff(&self, user_id: &str, staff: bool) -> Result<(), StoreError> {
        self.update_doc::<UserDoc, _>(GLOBAL, &user_key(user_id), |user| user.staff = staff)
            .map(|_| ())
    }

    pub(super) fn x_organizations(&self) -> Result<Vec<Organization>, StoreError> {
        let mut all: Vec<Organization> = self
            .query_docs::<OrgDoc>(GLOBAL, "SELECT * FROM c WHERE c.kind = 'org'", &[])?
            .into_iter()
            .map(organization_from)
            .collect();
        all.sort_by(|a, b| a.slug.cmp(&b.slug));
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_over_the_limit_is_a_hash_and_a_shorter_one_does_not_move() {
        let fits = format!("{}@x.org", "a".repeat(249 - 6));
        assert_eq!(fits.chars().count(), 249);
        assert_eq!(email_id(&fits), format!("email:{fits}"));
        for length in [250, 254, 400] {
            let long = format!("{}@x.org", "A".repeat(length - 6));
            let id = email_id(&long);
            assert_eq!(id.chars().count(), "email-h:".len() + 64, "{length}");
            assert_eq!(id, email_id(&long.to_ascii_lowercase()), "{length}");
            assert_ne!(id, email_id(&format!("b{long}")));
        }
        // An escape that makes the id longer counts, and the tail of an event id is kept.
        let escaped = format!("{}/@x.org", "a".repeat(241));
        assert!(email_id(&escaped).starts_with("email-h:"));
        let stick = ck_protocol::StickId::parse("stick-a").expect("id");
        let id = super::super::event_id(&stick, &"b".repeat(300), 7);
        assert!(id.starts_with("ev:stick-a-h:") && id.ends_with(":00000000000000000007"));
        assert!(id.chars().count() <= 255);
    }

    #[test]
    fn an_ordinary_address_keeps_the_id_it_always_had() {
        assert_eq!(
            email_id("Ana.Pop+x@Example.org"),
            "email:ana.pop+x@example.org"
        );
        assert_eq!(
            email_id("o'brien_ünï@example.org"),
            "email:o'brien_ünï@example.org"
        );
        // A `%` that is no escape stays.
        assert_eq!(email_id("50%off@example.org"), "email:50%off@example.org");
    }

    #[test]
    fn only_an_address_with_a_percent_escape_has_a_legacy_id() {
        assert_eq!(legacy_email_id("ana@example.org"), None);
        assert_eq!(legacy_email_id("a/b@example.org"), None);
        assert_eq!(legacy_email_id("50%off@example.org"), None);
        assert_eq!(
            legacy_email_id("A%2Fb@example.org").as_deref(),
            Some("email:a%2fb@example.org")
        );
        // Both a refused character and an escape: it could never have been stored.
        assert_eq!(legacy_email_id("a/%2Fb@example.org"), None);
    }

    #[test]
    fn the_characters_cosmos_refuses_are_escaped_and_no_two_addresses_share_an_id() {
        assert_eq!(
            email_id("a/b\\c?d#e@x.org"),
            "email:a%2Fb%5Cc%3Fd%23e@x.org"
        );
        assert_eq!(email_id("a\tb@x.org"), "email:a%09b@x.org");
        // Other control characters are fine for Cosmos and keep the id they had.
        assert_eq!(email_id("a\u{7}b@x.org"), "email:a\u{7}b@x.org");
        // `/` written as an escape in the address is not the same address as `/`.
        assert_ne!(email_id("a%2Fb@x.org"), email_id("a/b@x.org"));
        assert_eq!(email_id("a%2Fb@x.org"), "email:a%252fb@x.org");
        assert_eq!(email_id("é/@x.org"), "email:é%2F@x.org");
    }
}

/// What an older version wrote: a claim under the address as it was, which a literal `%XX` in the
/// address keeps from being the escaped id. Needs the emulator (see docs/configuration.md).
#[cfg(all(test, feature = "cosmos-emulator"))]
mod legacy_claims {
    use super::*;
    use crate::store::NewUser;

    #[test]
    fn an_address_claimed_under_its_legacy_id_is_still_found_taken_and_swept() {
        let (Ok(endpoint), Ok(key)) = (
            std::env::var("CK_TEST_COSMOS_ENDPOINT"),
            std::env::var("CK_TEST_COSMOS_KEY"),
        ) else {
            assert!(
                std::env::var("CK_TEST_COSMOS_REQUIRED").as_deref() != Ok("1"),
                "CK_TEST_COSMOS_REQUIRED=1 but CK_TEST_COSMOS_ENDPOINT or CK_TEST_COSMOS_KEY is not set"
            );
            eprintln!("skipped: no Cosmos DB emulator");
            return;
        };
        let nanos = OffsetDateTime::now_utc().unix_timestamp_nanos();
        let container = format!("legacy-{}-{nanos}", std::process::id());
        CosmosStore::create_emulator_container(
            &endpoint,
            &key,
            "West Europe",
            "ckhub-test",
            &container,
        )
        .expect("container");
        let store = CosmosStore::connect(
            &endpoint,
            "West Europe",
            "ckhub-test",
            &container,
            super::super::CosmosAuth::Key(key.clone()),
        )
        .expect("connect");

        let address = "A%2Fb@example.org";
        let new = |at| NewUser {
            email: address.to_owned(),
            password_hash: "hash".to_owned(),
            email_verified_at: None,
            created_at: OffsetDateTime::from_unix_timestamp(at).expect("time"),
            pending: false,
        };
        let user = store
            .x_create_user(new(10))
            .expect("write")
            .expect("a new account");
        // Move its claim to the id an older version used.
        let legacy = legacy_email_id(address).expect("a legacy id");
        assert_ne!(legacy, email_id(address));
        assert!(
            store
                .delete_doc(GLOBAL, &email_id(address))
                .expect("delete")
        );
        let claim = EmailDoc {
            id: legacy.clone(),
            pk: GLOBAL.to_owned(),
            kind: "email".to_owned(),
            user_id: user.id.clone(),
        };
        assert!(
            store
                .create_doc(GLOBAL, &legacy, &claim)
                .expect("legacy claim")
        );

        let found = store
            .x_user_by_email(address)
            .expect("read")
            .expect("found");
        assert_eq!(found.id, user.id);
        assert!(
            store
                .x_user_by_email("a%2fB@EXAMPLE.org")
                .expect("read")
                .is_some()
        );
        assert!(
            store.x_create_user(new(11)).expect("write").is_none(),
            "the address is taken, though the escaped id is free"
        );
        assert!(
            store
                .read::<EmailDoc>(GLOBAL, &email_id(address))
                .expect("read")
                .is_none()
        );

        // The sweep of an unconfirmed account removes the claim it really has.
        store
            .x_delete_unverified_users_before(
                OffsetDateTime::from_unix_timestamp(100).expect("time"),
            )
            .expect("swept");
        assert!(store.x_user(&user.id).expect("read").is_none());
        assert!(
            store
                .read::<EmailDoc>(GLOBAL, &legacy)
                .expect("read")
                .is_none()
        );
        drop(store);
        let _ = CosmosStore::delete_emulator_container(
            &endpoint,
            &key,
            "West Europe",
            "ckhub-test",
            &container,
        );
    }
}
