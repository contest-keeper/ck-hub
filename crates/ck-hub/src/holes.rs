//! Gap repair (W1 1.4): the Hub records the events of a boot it knows were made and does not
//! have, asks the stick for them with `resend`, and takes a re-sent event into the hole only when
//! it links into the chain on both sides.

use ck_protocol::{Action, Command, Event, FIRST_PREV_HASH, QueueGap, SignedCommand, StickId};
use time::{Duration, OffsetDateTime};

use crate::hub::Hub;
use crate::lock::Locked;
use crate::store::{Hole, HoleState, StoreError};

/// How often the Hub asks for one hole before it gives up.
pub const MAX_ASKS: u32 = 3;

/// The time between two asks for one stick, and the time a new hole waits before the first: an
/// event the heartbeat counted may still be on its way.
pub const ASK_EVERY: Duration = Duration::minutes(1);

/// How long a `resend` command lives: long enough for one or two heartbeats.
const RESEND_LIFETIME: Duration = Duration::minutes(2);

impl Hub {
    /// Whether `stick` may have open holes. Unknown after a start, so the store is asked once.
    ///
    /// shortcut: kept in this process only, which is right while the Hub runs as one replica
    /// (`max_replicas = 1`); keep it in the store if the Hub ever runs as several.
    fn may_have_holes(&self, organization: &str, stick: &StickId) -> Result<bool, StoreError> {
        if let Some(known) = self.open_holes.locked().get(stick) {
            return Ok(*known);
        }
        self.recount_holes(organization, stick)
    }

    /// Reads from the store whether `stick` has open holes. The cache stays locked from the read
    /// to the write, so a hole recorded in between (which sets it afterwards) is never forgotten.
    fn recount_holes(&self, organization: &str, stick: &StickId) -> Result<bool, StoreError> {
        let mut known = self.open_holes.locked();
        let any = !self.store.holes(organization, stick, true)?.is_empty();
        known.insert(stick.clone(), any);
        Ok(any)
    }

    /// Records that events `from` to `to` of `boot` are missing. The caller holds the stick's
    /// write lock.
    pub(crate) fn note_hole(
        &self,
        organization: &str,
        stick: &StickId,
        boot: &str,
        (from, to): (u64, u64),
        now: OffsetDateTime,
    ) {
        if from == 0 || from > to {
            return;
        }
        let hole = Hole {
            stick_id: stick.clone(),
            boot_id: boot.to_owned(),
            found_from: from,
            from_seq: from,
            to_seq: to,
            attempts: 0,
            last_asked: now,
            state: HoleState::Open,
        };
        // A hole that is not kept is only not repaired: the event that showed it is kept anyway.
        let added = (|| {
            if self.may_have_holes(organization, stick)? && self.widen_hole(organization, &hole)? {
                return Ok(());
            }
            self.add_hole_above_settled(organization, hole)
        })();
        match added {
            Ok(()) => {
                self.open_holes.locked().insert(stick.clone(), true);
            }
            Err(error) => tracing::error!("a hole in the events was not recorded: {error}"),
        }
    }

    /// An open hole of the boot already reaches `wider` (it overlaps it or ends just below it):
    /// it reaches to the new end now, so no second hole covers the same events. `false` when
    /// there is none.
    fn widen_hole(&self, organization: &str, wider: &Hole) -> Result<bool, StoreError> {
        for _ in 0..3 {
            let Some(seen) = self
                .store
                .holes(organization, &wider.stick_id, true)?
                .into_iter()
                .find(|h| {
                    h.boot_id == wider.boot_id
                        && h.from_seq <= wider.to_seq
                        && wider.from_seq <= h.to_seq + 1
                })
            else {
                return Ok(false);
            };
            if seen.to_seq >= wider.to_seq {
                return Ok(true);
            }
            let hole = Hole {
                to_seq: wider.to_seq,
                ..seen.clone()
            };
            // Lost to another writer (an ask or a fill): read it again, or the end stays uncovered.
            if self.store.replace_hole(organization, &seen, &hole)? {
                return Ok(true);
            }
        }
        Err(StoreError(
            "a hole could not be widened: too many writers at once".to_owned(),
        ))
    }

    /// Adds `hole`. A settled hole recorded from the same start keeps its range, and what lies
    /// above it is recorded as a hole of its own.
    fn add_hole_above_settled(&self, organization: &str, mut hole: Hole) -> Result<(), StoreError> {
        for _ in 0..3 {
            if self.store.add_hole(organization, &hole)? {
                return Ok(());
            }
            let Some(settled) = self
                .store
                .holes(organization, &hole.stick_id, false)?
                .into_iter()
                .find(|h| h.boot_id == hole.boot_id && h.found_from == hole.found_from)
            else {
                return Ok(());
            };
            if settled.to_seq >= hole.to_seq {
                return Ok(());
            }
            hole.found_from = settled.to_seq + 1;
            hole.from_seq = hole.found_from;
        }
        Ok(())
    }

    /// The open hole of `boot` that `seq` is in.
    fn hole_of(
        &self,
        organization: &str,
        stick: &StickId,
        boot: &str,
        seq: u64,
    ) -> Result<Option<Hole>, StoreError> {
        if !self.may_have_holes(organization, stick)? {
            return Ok(None);
        }
        Ok(self
            .store
            .holes(organization, stick, true)?
            .into_iter()
            .find(|h| h.boot_id == boot && (h.from_seq..=h.to_seq).contains(&seq)))
    }

    /// Whether a re-sent `event`, below the newest of its boot, may fill a hole: it is inside an
    /// open one, and it links to the kept event before it and the kept event after it. Its
    /// signature was checked with the stick's key before this; a key per boot comes with W2 2.6.
    pub(crate) fn fits_hole(&self, organization: &str, event: &Event) -> Result<bool, StoreError> {
        let stick = &event.stick_id;
        let boot = event.boot_id.as_str();
        if self
            .hole_of(organization, stick, boot, event.seq)?
            .is_none()
        {
            return Ok(false);
        }
        // An event the Hub already has stays a repeat, even where an open hole still covers it.
        if self
            .store
            .event_of_boot(organization, stick, boot, event.seq)?
            .is_some()
        {
            return Ok(false);
        }
        let hash = |e: &Event| ck_crypto::sha256_hex(&e.canonical_bytes());
        // A forged event cannot be slipped between two real ones: both links must hold. The link
        // to the next one is checked where the Hub has it (W1 1.4); a resend comes in order, so
        // the bottom of a wider hole is checked against the event before it only.
        let before = if event.seq == 1 {
            event.prev_hash == FIRST_PREV_HASH
        } else {
            self.store
                .event_of_boot(organization, stick, boot, event.seq - 1)?
                .is_some_and(|prev| event.prev_hash == hash(&prev.event))
        };
        if !before {
            return Ok(false);
        }
        Ok(self
            .store
            .event_of_boot(organization, stick, boot, event.seq + 1)?
            .is_none_or(|next| next.event.prev_hash == hash(event)))
    }

    /// Takes `seq` of `boot` out of the open hole it is in, now that it is kept.
    pub(crate) fn fill_hole(
        &self,
        organization: &str,
        stick: &StickId,
        boot: &str,
        seq: u64,
    ) -> Result<(), StoreError> {
        for _ in 0..3 {
            let Some(seen) = self.hole_of(organization, stick, boot, seq)? else {
                return Ok(());
            };
            // Events that come back earn the rest of the hole asks of its own.
            let mut hole = Hole {
                attempts: 0,
                ..seen.clone()
            };
            let mut rest = None;
            if hole.from_seq == hole.to_seq {
                hole.attempts = seen.attempts;
                hole.state = HoleState::Filled;
            } else if seq == hole.from_seq {
                hole.from_seq += 1;
            } else if seq == hole.to_seq {
                hole.to_seq -= 1;
            } else {
                rest = Some(Hole {
                    found_from: seq + 1,
                    from_seq: seq + 1,
                    ..hole.clone()
                });
                hole.to_seq = seq - 1;
            }
            if self.store.replace_hole(organization, &seen, &hole)? {
                if let Some(rest) = &rest {
                    self.add_hole_above_settled(organization, rest.clone())?;
                }
                self.recount_holes(organization, stick)?;
                return Ok(());
            }
        }
        Err(StoreError(
            "a hole could not be updated: too many writers at once".to_owned(),
        ))
    }

    /// Settles the open holes a `queue_gap` event covers: the stick cannot send those events.
    pub(crate) fn close_holes(
        &self,
        organization: &str,
        event: &Event,
        gap: &QueueGap,
    ) -> Result<(), StoreError> {
        let stick = &event.stick_id;
        if !self.may_have_holes(organization, stick)? {
            return Ok(());
        }
        let boot = gap.boot_id.as_deref().unwrap_or(&event.boot_id);
        for seen in self.store.holes(organization, stick, true)? {
            if seen.boot_id != boot || gap.to_seq < seen.from_seq || gap.from_seq > seen.to_seq {
                continue;
            }
            let mut hole = seen.clone();
            // What the gap leaves above it is still asked for, as a hole of its own.
            let rest = (gap.to_seq < seen.to_seq).then(|| Hole {
                found_from: gap.to_seq + 1,
                from_seq: gap.to_seq + 1,
                ..seen.clone()
            });
            if gap.from_seq > seen.from_seq {
                hole.to_seq = gap.from_seq - 1;
            } else if let Some(rest) = &rest {
                // Nothing is left below the gap: the hole moves up past it.
                hole.from_seq = rest.from_seq;
            } else {
                hole.state = HoleState::Lost;
            }
            let rest = rest.filter(|_| gap.from_seq > seen.from_seq);
            // Lost to another writer: the hole is asked for once more, and the stick says again.
            if self.store.replace_hole(organization, &seen, &hole)?
                && let Some(rest) = &rest
            {
                self.add_hole_above_settled(organization, rest.clone())?;
            }
        }
        self.recount_holes(organization, stick).map(|_| ())
    }

    /// At most one `resend` for the reply to a stick that takes it: for its oldest open hole, at
    /// most once a minute and [`MAX_ASKS`] times per hole.
    pub(crate) fn resend_for_reply(
        &self,
        organization: &str,
        stick: &StickId,
        now: OffsetDateTime,
    ) -> Result<Option<SignedCommand>, StoreError> {
        if !self.may_have_holes(organization, stick)? {
            return Ok(None);
        }
        let holes = self.store.holes(organization, stick, true)?;
        // One ask a minute for the whole stick, whichever hole it was for.
        if holes
            .iter()
            .any(|h| h.attempts > 0 && now - h.last_asked < ASK_EVERY)
        {
            return Ok(None);
        }
        for seen in holes {
            // After the last ask, the answer may come for as long as the command lives.
            let wait = if seen.attempts >= MAX_ASKS {
                RESEND_LIFETIME
            } else {
                ASK_EVERY
            };
            if now - seen.last_asked < wait {
                continue;
            }
            // Events that arrived some other way since are not asked for.
            let kept = self.kept_from(organization, &seen)?;
            if kept.state != HoleState::Open {
                self.store.replace_hole(organization, &seen, &kept)?;
                continue;
            }
            return self.ask(organization, stick, &seen, &kept, now);
        }
        self.recount_holes(organization, stick)?;
        Ok(None)
    }

    /// `seen` without the events at its start that are kept by now, or settled when all are.
    fn kept_from(&self, organization: &str, seen: &Hole) -> Result<Hole, StoreError> {
        let mut hole = seen.clone();
        while hole.from_seq <= hole.to_seq
            && self
                .store
                .event_of_boot(organization, &hole.stick_id, &hole.boot_id, hole.from_seq)?
                .is_some()
        {
            hole.from_seq += 1;
        }
        if hole.from_seq > hole.to_seq {
            hole.from_seq = seen.from_seq;
            hole.state = HoleState::Filled;
        } else if hole.from_seq > seen.from_seq {
            // Events came back some other way: the rest gets asks of its own.
            hole.attempts = 0;
        } else if hole.attempts >= MAX_ASKS {
            hole.state = HoleState::GaveUp;
        }
        Ok(hole)
    }

    /// Counts the ask before it is signed, so two heartbeats at once do not both ask, and only
    /// when a command can go out.
    fn ask(
        &self,
        organization: &str,
        stick: &StickId,
        seen: &Hole,
        kept: &Hole,
        now: OffsetDateTime,
    ) -> Result<Option<SignedCommand>, StoreError> {
        let asked = Hole {
            attempts: kept.attempts + 1,
            last_asked: now,
            ..kept.clone()
        };
        let Some((_, token, _)) = self.stick_secret(stick)? else {
            return Ok(None);
        };
        let issued_at = now.replace_nanosecond(0).unwrap_or(now);
        // The protocol takes a range of at most MAX_RESEND_SPAN events; the rest is asked next.
        let to_seq = asked.to_seq.min(
            asked
                .from_seq
                .saturating_add(ck_protocol::MAX_RESEND_SPAN - 1),
        );
        let command = Command {
            id: crate::commands::new_command_id(),
            stick_id: stick.clone(),
            issued_at: issued_at.into(),
            expires_at: (issued_at + RESEND_LIFETIME).into(),
            action: Action::Resend {
                boot_id: asked.boot_id.clone(),
                from_seq: asked.from_seq,
                to_seq,
            },
        };
        // The stick would refuse a command that fails its own checks; a boot id it could not
        // have sent never gets here, but the check is the same one the stick makes.
        if command.check(stick, issued_at.into()).is_err() {
            // Never askable: given up, so the holes after it are asked for.
            let lost = Hole {
                state: HoleState::GaveUp,
                ..kept.clone()
            };
            self.store.replace_hole(organization, seen, &lost)?;
            return Ok(None);
        }
        if !self.store.replace_hole(organization, seen, &asked)? {
            return Ok(None);
        }
        Ok(Some(crate::commands::sign_for_delivery(&token, command)))
    }
}
