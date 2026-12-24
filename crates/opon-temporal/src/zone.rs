//! Time zones as Temporal sees them.

use crate::iso::{IsoDate, IsoDateTime, MAX_INSTANT, Time, check_epoch_ns};
use crate::round::{RoundingMode, round_to_increment};
use crate::{Result, range};
use opon_num::date::{LocalOffsets, Zone};
use std::sync::Arc;

const SECOND: i128 = 1_000_000_000;
pub(crate) const MINUTE: i64 = 60_000_000_000;

/// An available time zone.
#[derive(Clone, Debug)]
pub enum TimeZone {
    /// Minutes ahead of UTC.
    Offset(i16),
    Named(Arc<Zone>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disambiguation {
    Compatible,
    Earlier,
    Later,
    Reject,
}

/// The `offset` option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OffsetOption {
    Prefer,
    Use,
    Ignore,
    Reject,
}

/// What an offset beside a time zone means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OffsetBehaviour {
    /// It is there, in nanoseconds, and the `offset` option decides.
    Option(i64),
    /// The time is in UTC.
    Exact,
    /// There is none.
    Wall,
}

/// The instants of a local time, in order, or the offsets around the gap that
/// skipped it, in nanoseconds.
enum Possible {
    One(i128),
    Two(i128, i128),
    Skipped { before: i64, after: i64 },
}

impl TimeZone {
    /// The identifier.
    pub fn id(&self) -> String {
        match self {
            TimeZone::Offset(minutes) => crate::format::offset_minutes(*minutes),
            TimeZone::Named(zone) => zone.name().to_owned(),
        }
    }

    /// `GetOffsetNanosecondsFor`
    pub fn offset_ns(&self, epoch_ns: i128) -> i64 {
        match self {
            TimeZone::Offset(minutes) => *minutes as i64 * MINUTE,
            TimeZone::Named(zone) => zone.period_at_ns(epoch_ns).offset as i64 * SECOND as i64,
        }
    }

    /// `GetISODateTimeFor`
    pub fn date_time(&self, epoch_ns: i128) -> IsoDateTime {
        IsoDateTime::from_epoch_ns(epoch_ns + self.offset_ns(epoch_ns) as i128)
    }

    /// `GetPossibleEpochNanoseconds`
    fn possible(&self, local: IsoDateTime) -> Result<Possible> {
        let ns = local.epoch_ns();
        let zone = match self {
            TimeZone::Offset(minutes) => {
                return Ok(Possible::One(check_epoch_ns(
                    ns - *minutes as i128 * MINUTE as i128,
                )?));
            }
            TimeZone::Named(zone) => zone,
        };
        let at = |offset: i32| check_epoch_ns(ns - offset as i128 * SECOND);
        let local = ns.div_euclid(SECOND) as i64;
        // Two days inside a period no other offset can apply, and most times
        // are.
        const MARGIN: i64 = 2 * 86_400;
        let period = zone.period(local);
        let sure = period.start.saturating_add(MARGIN)..period.end.saturating_sub(MARGIN);
        if sure.contains(&local) {
            return Ok(Possible::One(at(period.offset)?));
        }
        Ok(match zone.local_offsets(local) {
            LocalOffsets::One(offset) => Possible::One(at(offset)?),
            LocalOffsets::Two(first, second) => Possible::Two(at(first)?, at(second)?),
            LocalOffsets::None(before, after) => Possible::Skipped {
                before: before as i64 * SECOND as i64,
                after: after as i64 * SECOND as i64,
            },
        })
    }

    /// `GetEpochNanosecondsFor`
    pub fn epoch_ns(&self, local: IsoDateTime, disambiguation: Disambiguation) -> Result<i128> {
        self.disambiguate(self.possible(local)?, local, disambiguation)
    }

    /// `DisambiguatePossibleEpochNanoseconds`
    fn disambiguate(
        &self,
        possible: Possible,
        local: IsoDateTime,
        disambiguation: Disambiguation,
    ) -> Result<i128> {
        use Disambiguation::*;
        match (possible, disambiguation) {
            (Possible::One(ns), _) => Ok(ns),
            (Possible::Two(ns, _), Earlier | Compatible) => Ok(ns),
            (Possible::Two(_, ns), Later) => Ok(ns),
            (Possible::Two(..), Reject) => range("Local time is ambiguous in the time zone"),
            // Moving a skipped time by the length of the gap, and taking that
            // time's offset, is the same as taking the other side's offset.
            (Possible::Skipped { after, .. }, Earlier) => {
                check_epoch_ns(local.epoch_ns() - after as i128)
            }
            (Possible::Skipped { before, .. }, Later | Compatible) => {
                check_epoch_ns(local.epoch_ns() - before as i128)
            }
            (Possible::Skipped { .. }, Reject) => {
                range("Local time does not exist in the time zone")
            }
        }
    }

    /// `GetStartOfDay`
    pub fn start_of_day(&self, date: IsoDate) -> Result<i128> {
        let local = date.at(Time::MIDNIGHT);
        match (self.possible(local)?, self) {
            (Possible::One(ns) | Possible::Two(ns, _), _) => Ok(ns),
            (Possible::Skipped { before, .. }, TimeZone::Named(zone)) => {
                // The day starts when the gap ends.
                let after = zone.period_at_ns(local.epoch_ns() - before as i128);
                check_epoch_ns(after.start as i128 * SECOND)
            }
            (Possible::Skipped { .. }, TimeZone::Offset(_)) => unreachable!("offsets have no gaps"),
        }
    }

    /// `InterpretISODateTimeOffset`. Without a time, it is the start of the
    /// day. `match_minutes` accepts an offset that was rounded to minutes.
    pub fn interpret(
        &self,
        date: IsoDate,
        time: Option<Time>,
        behaviour: OffsetBehaviour,
        disambiguation: Disambiguation,
        option: OffsetOption,
        match_minutes: bool,
    ) -> Result<i128> {
        let Some(time) = time else {
            return self.start_of_day(date);
        };
        let local = date.at(time);
        let offset = match (behaviour, option) {
            (OffsetBehaviour::Wall, _) | (OffsetBehaviour::Option(_), OffsetOption::Ignore) => {
                return self.epoch_ns(local, disambiguation);
            }
            (OffsetBehaviour::Exact, _) => return check_epoch_ns(local.epoch_ns()),
            (OffsetBehaviour::Option(offset), OffsetOption::Use) => {
                return check_epoch_ns(local.epoch_ns() - offset as i128);
            }
            (OffsetBehaviour::Option(offset), _) => offset as i128,
        };
        date.check_days()?;
        let utc = local.epoch_ns();
        let possible = self.possible(local)?;
        let candidates = match possible {
            Possible::One(ns) => [Some(ns), None],
            Possible::Two(first, second) => [Some(first), Some(second)],
            Possible::Skipped { .. } => [None, None],
        };
        for candidate in candidates.into_iter().flatten() {
            let theirs = utc - candidate;
            let rounded = || round_to_increment(theirs, MINUTE as i128, RoundingMode::HalfExpand);
            if theirs == offset || match_minutes && rounded() == offset {
                return Ok(candidate);
            }
        }
        if option == OffsetOption::Reject {
            return range("Offset is invalid for the local time in the time zone");
        }
        self.disambiguate(possible, local, disambiguation)
    }

    /// `GetNamedTimeZoneNextTransition`
    pub fn next_transition(&self, epoch_ns: i128) -> Option<i128> {
        let TimeZone::Named(zone) = self else {
            return None;
        };
        let mut period = zone.period_at_ns(epoch_ns);
        while period.end != i64::MAX && period.end as i128 * SECOND <= MAX_INSTANT {
            let next = zone.period(period.end);
            // Periods also end when only the name or the kind of time changes.
            if next.offset != period.offset {
                return Some(period.end as i128 * SECOND);
            }
            period = next;
        }
        None
    }

    /// `GetNamedTimeZonePreviousTransition`
    pub fn previous_transition(&self, epoch_ns: i128) -> Option<i128> {
        let TimeZone::Named(zone) = self else {
            return None;
        };
        let mut period = zone.period_at_ns(epoch_ns - 1);
        while period.start != i64::MIN && period.start as i128 * SECOND >= -MAX_INSTANT {
            let previous = zone.period(period.start - 1);
            if previous.offset != period.offset {
                return Some(period.start as i128 * SECOND);
            }
            period = previous;
        }
        None
    }
}
