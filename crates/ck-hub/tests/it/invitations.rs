use std::sync::{Arc, Mutex};

use ck_hub::{
    AcceptError, Hub, INVITATION_LIFETIME_DAYS, InviteError, LoginError, MAX_MAILS_PER_ADDRESS,
    Mailer, MemberError, MemoryMailer, PasswordCost, Registry, Role, StaffError, Store,
    token_after,
};
use time::{Duration, OffsetDateTime};

use crate::cosmos_fixture::TestCosmos;

const PASSWORD: &str = "correct horse battery";
const SLUG: &str = "rcpc";

struct Setup {
    hub: Hub,
    store: Arc<TestCosmos>,
    mailer: Arc<MemoryMailer>,
    now: Arc<Mutex<OffsetDateTime>>,
}

impl Setup {
    fn session(&self, email: &str) -> String {
        if self.hub.login(email, PASSWORD).is_err() {
            self.hub.create_user(email, PASSWORD).expect("user");
        }
        self.hub.login(email, PASSWORD).expect("login").0
    }

    fn member(&self, email: &str, role: Role) -> String {
        self.hub.create_user(email, PASSWORD).expect("user");
        self.hub.add_member(SLUG, email, role).expect("member");
        self.session(email)
    }

    fn invite_token(&self, to: &str) -> String {
        let mail = self.mailer.last_to(to).expect("a mail");
        token_after(&mail.body, "#invite=").expect("a token")
    }
}

fn setup() -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let now = Arc::new(Mutex::new(
        "2026-11-15T10:00:00Z"
            .parse::<ck_protocol::Timestamp>()
            .expect("time")
            .as_offset_date_time(),
    ));
    let clock = {
        let now = Arc::clone(&now);
        Box::new(move || *now.lock().expect("clock"))
    };
    let mailer = Arc::new(MemoryMailer::default());
    let hub = Hub::new(
        Registry::empty(),
        Arc::clone(&store) as Arc<dyn Store>,
        None,
        clock,
    )
    .with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    })
    .with_mail(
        Arc::clone(&mailer) as Arc<dyn Mailer>,
        "https://hub.example/",
    );
    hub.create_user("owner@example.org", PASSWORD)
        .expect("owner");
    hub.create_organization(SLUG, "RCPC", "owner@example.org")
        .expect("organization");
    Some(Setup {
        hub,
        store,
        mailer,
        now,
    })
}

#[test]
fn an_owner_invites_an_admin_and_an_admin_invites_a_viewer_and_nobody_invites_more_than_their_own_level()
 {
    let Some(s) = setup() else { return };
    let owner = s.session("owner@example.org");
    let admin = s.member("admin@example.org", Role::Admin);
    let viewer = s.member("viewer@example.org", Role::Viewer);
    let invite = |session: &str, role| s.hub.invite(session, SLUG, "new@example.org", role);
    assert_eq!(invite(&owner, Role::Admin), Ok(()));
    assert_eq!(invite(&owner, Role::Viewer), Ok(()));
    assert_eq!(invite(&owner, Role::Owner), Err(InviteError::Forbidden));
    assert_eq!(invite(&admin, Role::Viewer), Ok(()));
    assert_eq!(invite(&admin, Role::Admin), Err(InviteError::Forbidden));
    assert_eq!(invite(&viewer, Role::Viewer), Err(InviteError::Forbidden));
    let stranger = s.session("stranger@example.org");
    assert_eq!(invite(&stranger, Role::Viewer), Err(InviteError::NotFound));
    assert_eq!(
        s.hub
            .invite("no session", SLUG, "x@example.org", Role::Viewer),
        Err(InviteError::Unauthorized)
    );
    assert_eq!(
        s.hub.invite(&owner, SLUG, "not an address", Role::Viewer),
        Err(InviteError::BadEmail)
    );
}

#[test]
fn an_invitation_is_accepted_only_by_the_account_with_that_address_and_only_once() {
    let Some(s) = setup() else { return };
    let owner = s.session("owner@example.org");
    s.hub
        .invite(&owner, SLUG, "Guest@Example.org", Role::Admin)
        .expect("invited");
    let token = s.invite_token("Guest@Example.org");
    let other = s.session("other@example.org");
    assert_eq!(
        s.hub.accept_invitation(&other, &token),
        Err(AcceptError::WrongAccount)
    );
    assert_eq!(
        s.hub.accept_invitation("no session", &token),
        Err(AcceptError::Unauthorized)
    );
    let guest = s.session("guest@example.org");
    assert!(s.hub.accept_invitation(&guest, &token).is_ok());
    let members = s.hub.members_of(&owner, SLUG).expect("members");
    assert!(
        members
            .iter()
            .any(|m| m.email == "guest@example.org" && m.role == Role::Admin)
    );
    assert_eq!(
        s.hub.accept_invitation(&guest, &token),
        Err(AcceptError::Invalid)
    );
    assert_eq!(
        s.hub.accept_invitation(&guest, "never existed"),
        Err(AcceptError::Invalid)
    );

    s.hub
        .invite(&owner, SLUG, "late@example.org", Role::Viewer)
        .expect("invited");
    let late = s.invite_token("late@example.org");
    *s.now.lock().expect("clock") +=
        Duration::days(INVITATION_LIFETIME_DAYS) + Duration::minutes(1);
    let late_session = s.session("late@example.org");
    assert_eq!(
        s.hub.accept_invitation(&late_session, &late),
        Err(AcceptError::Invalid)
    );
}

#[test]
fn inviting_again_replaces_the_open_invitation_and_the_old_link_stops_working() {
    let Some(s) = setup() else { return };
    let owner = s.session("owner@example.org");
    s.hub
        .invite(&owner, SLUG, "guest@example.org", Role::Viewer)
        .expect("first");
    let first = s.invite_token("guest@example.org");
    s.hub
        .invite(&owner, SLUG, "guest@example.org", Role::Admin)
        .expect("second");
    let second = s.invite_token("guest@example.org");
    assert_ne!(first, second);
    let guest = s.session("guest@example.org");
    assert_eq!(
        s.hub.accept_invitation(&guest, &first),
        Err(AcceptError::Invalid)
    );
    assert!(s.hub.accept_invitation(&guest, &second).is_ok());
    assert_eq!(s.hub.invitations_of(&owner, SLUG).expect("list"), vec![]);
}

#[test]
fn inviting_an_unknown_address_and_a_member_look_the_same_to_the_caller() {
    let Some(s) = setup() else { return };
    let owner = s.session("owner@example.org");
    s.member("bo@example.org", Role::Viewer);
    assert_eq!(
        s.hub.invite(&owner, SLUG, "bo@example.org", Role::Viewer),
        Ok(())
    );
    let mail = s.mailer.last_to("bo@example.org").expect("a notice");
    assert!(!mail.body.contains("#invite="), "{}", mail.body);
    assert_eq!(
        s.hub
            .invite(&owner, SLUG, "nobody@example.org", Role::Viewer),
        Ok(())
    );
    assert!(
        s.mailer
            .last_to("nobody@example.org")
            .expect("a mail")
            .body
            .contains("https://hub.example/#invite=")
    );
    // Only the unknown address left an invitation.
    assert_eq!(s.hub.invitations_of(&owner, SLUG).expect("list").len(), 1);
}

#[test]
fn invitation_mail_is_limited_like_other_mail() {
    let Some(s) = setup() else { return };
    let owner = s.session("owner@example.org");
    for _ in 0..MAX_MAILS_PER_ADDRESS + 2 {
        s.hub
            .invite(&owner, SLUG, "guest@example.org", Role::Viewer)
            .expect("same answer every time");
    }
    let sent = s
        .mailer
        .sent()
        .iter()
        .filter(|mail| mail.to == "guest@example.org")
        .count();
    assert_eq!(sent, MAX_MAILS_PER_ADDRESS as usize);
}

#[test]
fn members_are_listed_and_removed_by_the_rules_and_the_last_owner_stays() {
    let Some(s) = setup() else { return };
    let owner = s.session("owner@example.org");
    let admin = s.member("admin@example.org", Role::Admin);
    let other_admin = s.member("admin2@example.org", Role::Admin);
    let viewer = s.member("viewer@example.org", Role::Viewer);
    let id = |email: &str| {
        s.hub
            .members_of(&owner, SLUG)
            .expect("members")
            .into_iter()
            .find(|m| m.email == email)
            .expect("member")
            .user_id
    };
    assert_eq!(s.hub.members_of(&viewer, SLUG), Err(MemberError::Forbidden));
    assert_eq!(
        s.hub.remove_member(&admin, SLUG, &id("admin2@example.org")),
        Err(MemberError::Forbidden)
    );
    assert_eq!(
        s.hub.remove_member(&viewer, SLUG, &id("admin@example.org")),
        Err(MemberError::Forbidden)
    );
    assert_eq!(
        s.hub.remove_member(&admin, SLUG, &id("viewer@example.org")),
        Ok(())
    );
    assert_eq!(
        s.hub.remove_member(&owner, SLUG, &id("admin2@example.org")),
        Ok(())
    );
    assert_eq!(
        s.hub.remove_member(&owner, SLUG, "no such user"),
        Err(MemberError::NotFound)
    );
    // Someone removed loses access at once; anyone may leave.
    assert_eq!(
        s.hub.members_of(&other_admin, SLUG),
        Err(MemberError::NotFound)
    );
    assert_eq!(
        s.hub.remove_member(&owner, SLUG, &id("owner@example.org")),
        Err(MemberError::LastOwner)
    );
    assert_eq!(
        s.hub.remove_member(&admin, SLUG, &id("admin@example.org")),
        Ok(())
    );
}

#[test]
fn only_owners_change_roles_and_a_lowered_admin_loses_admin_rights_at_once() {
    let Some(s) = setup() else { return };
    let owner = s.session("owner@example.org");
    let admin = s.member("admin@example.org", Role::Admin);
    let viewer = s.member("viewer@example.org", Role::Viewer);
    let id = |email: &str| {
        s.hub
            .members_of(&owner, SLUG)
            .expect("members")
            .into_iter()
            .find(|m| m.email == email)
            .expect("member")
            .user_id
    };
    let (admin_id, viewer_id, owner_id) = (
        id("admin@example.org"),
        id("viewer@example.org"),
        id("owner@example.org"),
    );
    for session in [&admin, &viewer] {
        assert_eq!(
            s.hub
                .set_member_role(session, SLUG, &viewer_id, Role::Admin),
            Err(MemberError::Forbidden)
        );
    }
    assert_eq!(
        s.hub
            .set_member_role(&owner, SLUG, "no such user", Role::Admin),
        Err(MemberError::NotFound)
    );
    // A member of another organization is not found here.
    s.hub
        .create_user("other@example.org", PASSWORD)
        .expect("user");
    s.hub
        .create_organization("other", "Other", "other@example.org")
        .expect("organization");
    let other_id = s
        .hub
        .members_of(&s.session("other@example.org"), "other")
        .expect("members")[0]
        .user_id
        .clone();
    assert_eq!(
        s.hub.set_member_role(&owner, SLUG, &other_id, Role::Viewer),
        Err(MemberError::NotFound)
    );
    // Lowering the admin takes the admin routes away from the session they already hold.
    assert!(s.hub.invitations_of(&admin, SLUG).is_ok());
    assert_eq!(
        s.hub.set_member_role(&owner, SLUG, &admin_id, Role::Viewer),
        Ok(())
    );
    assert_eq!(
        s.hub.invitations_of(&admin, SLUG),
        Err(MemberError::Forbidden)
    );
    // Unchanged is fine; nobody changes their own role; a second owner can lower the first.
    assert_eq!(
        s.hub.set_member_role(&owner, SLUG, &admin_id, Role::Viewer),
        Ok(())
    );
    assert_eq!(
        s.hub.set_member_role(&owner, SLUG, &owner_id, Role::Admin),
        Err(MemberError::OwnRole)
    );
    assert_eq!(
        s.hub.set_member_role(&owner, SLUG, &viewer_id, Role::Owner),
        Ok(())
    );
    assert_eq!(
        s.hub.set_member_role(&owner, SLUG, &owner_id, Role::Admin),
        Err(MemberError::OwnRole),
        "also with a second owner"
    );
    assert_eq!(
        s.hub.set_member_role(&viewer, SLUG, &owner_id, Role::Admin),
        Ok(())
    );
    assert_eq!(
        s.hub.set_member_role(&owner, SLUG, &viewer_id, Role::Owner),
        Err(MemberError::Forbidden)
    );
}

#[test]
fn invitations_can_be_listed_and_revoked_by_those_who_may_make_them() {
    let Some(s) = setup() else { return };
    let owner = s.session("owner@example.org");
    let admin = s.member("admin@example.org", Role::Admin);
    s.hub
        .invite(&owner, SLUG, "a@example.org", Role::Admin)
        .expect("invited");
    s.hub
        .invite(&owner, SLUG, "v@example.org", Role::Viewer)
        .expect("invited");
    let list = s.hub.invitations_of(&admin, SLUG).expect("list");
    assert_eq!(list.len(), 2);
    let find = |email: &str| {
        list.iter()
            .find(|i| i.email == email)
            .expect("one")
            .id
            .clone()
    };
    assert_eq!(
        s.hub
            .revoke_invitation(&admin, SLUG, &find("a@example.org")),
        Err(MemberError::Forbidden)
    );
    assert_eq!(
        s.hub
            .revoke_invitation(&admin, SLUG, &find("v@example.org")),
        Ok(())
    );
    assert_eq!(
        s.hub
            .revoke_invitation(&owner, SLUG, &find("v@example.org")),
        Err(MemberError::NotFound)
    );
    let token = s.invite_token("a@example.org");
    assert_eq!(
        s.hub
            .revoke_invitation(&owner, SLUG, &find("a@example.org")),
        Ok(())
    );
    let guest = s.session("a@example.org");
    assert_eq!(
        s.hub.accept_invitation(&guest, &token),
        Err(AcceptError::Invalid)
    );
}

fn staff_session(s: &Setup) -> String {
    let session = s.session("staff@example.org");
    let account = s.hub.account(&session).expect("account");
    assert!(!account.staff);
    s.store.set_staff(&account.id, true).expect("staff");
    s.store.set_totp(&account.id, Some("sealed")).expect("totp");
    session
}

#[test]
fn staff_make_an_organization_and_invite_its_first_owner() {
    let Some(s) = setup() else { return };
    let staff = staff_session(&s);
    let made = s
        .hub
        .staff_create_organization(&staff, "club", "The Club", "first@example.org")
        .expect("made");
    assert_eq!(made.slug, "club");
    let token = s.invite_token("first@example.org");
    let first = s.session("first@example.org");
    assert!(s.hub.accept_invitation(&first, &token).is_ok());
    let members = s.hub.members_of(&first, "club").expect("members");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].role, Role::Owner);
    assert_eq!(members[0].email, "first@example.org");
}

#[test]
fn only_staff_may() {
    let Some(s) = setup() else { return };
    let owner = s.session("owner@example.org");
    assert_eq!(
        s.hub
            .staff_create_organization(&owner, "club", "Club", "a@example.org")
            .err(),
        Some(StaffError::Forbidden)
    );
    assert_eq!(
        s.hub.staff_organizations(&owner).err(),
        Some(StaffError::Forbidden)
    );
    assert_eq!(
        s.hub.staff_organizations("no session").err(),
        Some(StaffError::Unauthorized)
    );
}

#[test]
fn staff_see_slugs_and_names_but_no_sticks() {
    let Some(s) = setup() else { return };
    let staff = staff_session(&s);
    let all = s.hub.staff_organizations(&staff).expect("list");
    assert_eq!(all.len(), 1);
    assert_eq!((all[0].slug.as_str(), all[0].name.as_str()), (SLUG, "RCPC"));
    assert_eq!(
        s.hub.access(&staff, SLUG, Role::Viewer).err(),
        Some(ck_hub::AccessError::NotFound)
    );
}

#[test]
fn a_bad_slug_or_a_taken_slug_is_refused() {
    let Some(s) = setup() else { return };
    let staff = staff_session(&s);
    let make =
        |slug: &str, email: &str| s.hub.staff_create_organization(&staff, slug, "Name", email);
    assert_eq!(
        make("Bad Slug", "a@example.org").err(),
        Some(StaffError::BadSlug)
    );
    assert_eq!(
        make(SLUG, "a@example.org").err(),
        Some(StaffError::SlugTaken)
    );
    assert_eq!(
        make("fresh", "not an address").err(),
        Some(StaffError::BadEmail)
    );
}

#[test]
fn a_signed_up_account_waits_for_approval_unless_it_was_invited() {
    let Some(s) = setup() else { return };
    let owner = s.session("owner@example.org");
    let staff = s.session("staff@example.org");
    let staff_id = s.hub.account(&staff).expect("staff").id;
    s.store.set_staff(&staff_id, true).expect("staff");
    s.store.set_totp(&staff_id, Some("sealed")).expect("totp");
    s.hub
        .invite(&owner, SLUG, "asked@example.org", Role::Viewer)
        .expect("invited");
    let invitation = s.invite_token("asked@example.org");
    for email in ["asked@example.org", "stranger@example.org"] {
        s.hub.register_account(email, PASSWORD).expect("registered");
        let mail = s.mailer.last_to(email).expect("a mail");
        s.hub
            .verify_email(
                &token_after(&mail.body, "#verify=").expect("a token"),
                PASSWORD,
            )
            .expect("verified");
    }

    let (asked, _) = s.hub.login("asked@example.org", PASSWORD).expect("invited");
    s.hub
        .accept_invitation(&asked, &invitation)
        .expect("joined");
    assert_eq!(
        s.hub.login("stranger@example.org", PASSWORD).err(),
        Some(LoginError::Pending)
    );

    let waiting = s.hub.staff_pending_accounts(&staff).expect("list");
    assert_eq!(waiting.len(), 1);
    assert!(matches!(
        s.hub.staff_approve_account(&asked, &waiting[0].id),
        Err(StaffError::Forbidden)
    ));
    assert!(matches!(
        s.hub.staff_approve_account(&staff, &waiting[0].id),
        Ok(true)
    ));
    assert!(s.hub.login("stranger@example.org", PASSWORD).is_ok());
}

#[test]
fn an_invitee_sees_and_accepts_the_invitation_without_the_link() {
    let Some(s) = setup() else { return };
    let owner = s.session("owner@example.org");
    let invitee = s.session("asked@example.org");
    let other = s.session("other@example.org");
    s.hub
        .invite(&owner, SLUG, "Asked@example.org", Role::Viewer)
        .expect("invited");
    let account = s.hub.account(&invitee).expect("account");
    let open = s.hub.invitations_for(&account).expect("list");
    assert_eq!(open.len(), 1);
    let id = &open[0].0.id;
    assert_eq!(
        s.hub.accept_own_invitation(&other, id).err(),
        Some(AcceptError::Invalid)
    );
    let joined = s.hub.accept_own_invitation(&invitee, id).expect("joined");
    assert_eq!(joined.role, Role::Viewer);
    assert_eq!(s.hub.invitations_for(&account).expect("list").len(), 0);
}
