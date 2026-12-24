//! From arguments to Temporal's values: the `ToTemporal...` operations.

use super::options::{Options, ascii};
use super::*;
use crate::convert::Hint;
use crate::string::JsString;
use opon_temporal::Overflow;
use opon_temporal::calendar::{Fields, Kind as FieldsKind, MonthCode, key};
use opon_temporal::iso::check_epoch_ns;
use opon_temporal::parse::{self, Goal, Parsed, ZoneId};
use opon_temporal::zone::{Disambiguation, OffsetBehaviour, OffsetOption};

/// What `relativeTo` is.
pub(super) enum RelativeTo {
    None,
    Date(PlainDate),
    Zoned(ZonedDateTime),
}

/// The date and calendar of an object that has them.
pub(crate) fn calendar_of(o: Object) -> Option<Calendar> {
    if o.kind() != Kind::Native {
        return None;
    }
    o.data::<PlainDate>()
        .map(|d| d.calendar)
        .or_else(|| o.data::<PlainDateTime>().map(|d| d.calendar))
        .or_else(|| o.data::<ZonedDateTime>().map(|d| d.calendar))
        .or_else(|| o.data::<PlainYearMonth>().map(|d| d.calendar))
        .or_else(|| o.data::<PlainMonthDay>().map(|d| d.calendar))
}

impl Runtime {
    // --- Numbers ------------------------------------------------------------------

    /// `ToIntegerWithTruncation`
    pub(super) fn to_integer_with_truncation(&mut self, value: Value) -> Result<f64> {
        if value.is_int() {
            return Ok(value.as_int() as f64);
        }
        let n = self.to_number(value)?;
        if !n.is_finite() {
            return self.throw_range("Expected a finite number");
        }
        Ok(n.trunc() + 0.0)
    }

    fn to_positive_integer_with_truncation(&mut self, value: Value) -> Result<f64> {
        let n = self.to_integer_with_truncation(value)?;
        if n <= 0.0 {
            return self.throw_range("Expected a positive number");
        }
        Ok(n)
    }

    /// `ToIntegerIfIntegral`
    pub(super) fn to_integer_if_integral(&mut self, value: Value) -> Result<f64> {
        if value.is_int() {
            return Ok(value.as_int() as f64);
        }
        let n = self.to_number(value)?;
        if !n.is_finite() || n.trunc() != n {
            return self.throw_range("Expected an integer");
        }
        Ok(n + 0.0)
    }

    /// `ToBigInt`, for an instant.
    pub(super) fn to_epoch_ns(&mut self, value: Value) -> Result<i128> {
        let n = self.to_bigint(value)?;
        // What does not fit is out of range as well.
        let n = crate::bigint::int(n).to_i128().unwrap_or(i128::MAX);
        self.temporal(if n == i128::MIN {
            check_epoch_ns(i128::MAX)
        } else {
            check_epoch_ns(n)
        })
    }

    // --- Calendars and time zones -----------------------------------------------------

    #[cold]
    fn throw_text<T>(&mut self, what: &str, text: JsString) -> Result<T> {
        let text = self.describe(text.into());
        self.throw_range(&format!("Invalid {what}: {text}"))
    }

    /// The `calendar` argument of a constructor: an identifier and nothing
    /// else.
    pub(super) fn to_calendar_argument(&mut self, value: Value) -> Result<Calendar> {
        if value.is_undefined() {
            return Ok(Calendar::Iso);
        }
        let Some(s) = value.as_string() else {
            return self.throw_type("Calendar must be a string");
        };
        match Calendar::from_id(&ascii(s)) {
            Some(calendar) => Ok(calendar),
            None => self.throw_text("calendar", s),
        }
    }

    /// `ToTemporalCalendarIdentifier`
    pub(super) fn to_calendar(&mut self, value: Value) -> Result<Calendar> {
        if let Some(calendar) = value.as_object().and_then(calendar_of) {
            return Ok(calendar);
        }
        let Some(s) = value.as_string() else {
            return self.throw_type("Calendar must be a string or a Temporal object");
        };
        let text = ascii(s);
        let known = Calendar::from_id(&text);
        match known.or_else(|| Calendar::from_id(parse::parse_calendar(&text)?)) {
            Some(calendar) => Ok(calendar),
            None => self.throw_text("calendar", s),
        }
    }

    /// `GetTemporalCalendarIdentifierWithISODefault`
    fn calendar_property(&mut self, o: Object) -> Result<Calendar> {
        if let Some(calendar) = calendar_of(o) {
            return Ok(calendar);
        }
        let value = self.get(o, self.temporal.key(Name::Calendar))?;
        if value.is_undefined() {
            Ok(Calendar::Iso)
        } else {
            self.to_calendar(value)
        }
    }

    /// The calendar of a string's annotation.
    fn annotated_calendar(&mut self, parsed: &Parsed, s: JsString) -> Result<Calendar> {
        match parsed
            .calendar
            .map_or(Some(Calendar::Iso), Calendar::from_id)
        {
            Some(calendar) => Ok(calendar),
            None => self.throw_text("calendar", s),
        }
    }

    fn zone_of_id(&mut self, id: Option<ZoneId>, s: JsString) -> Result<TimeZone> {
        let zone = match id {
            Some(ZoneId::Offset(minutes)) => Some(TimeZone::Offset(minutes)),
            Some(ZoneId::Name(name)) => self.time_zones.get(name).map(TimeZone::Named),
            None => None,
        };
        match zone {
            Some(zone) => Ok(zone),
            None => self.throw_text("time zone", s),
        }
    }

    /// The `timeZone` argument of a constructor: an identifier and nothing
    /// else.
    pub(super) fn to_time_zone_argument(&mut self, value: Value) -> Result<TimeZone> {
        let Some(s) = value.as_string() else {
            return self.throw_type("Time zone must be a string");
        };
        self.zone_of_id(parse::parse_zone_id(&ascii(s)), s)
    }

    /// `ToTemporalTimeZoneIdentifier`
    pub(super) fn to_time_zone(&mut self, value: Value) -> Result<TimeZone> {
        if let Some(zoned) = value.as_object().and_then(|o| o.data::<ZonedDateTime>()) {
            return Ok(zoned.zone.clone());
        }
        let Some(s) = value.as_string() else {
            return self.throw_type("Time zone must be a string or a Temporal.ZonedDateTime");
        };
        self.zone_of_id(parse::parse_time_zone(&ascii(s)), s)
    }

    /// `TimeZoneEquals`
    pub(super) fn time_zone_equals(&mut self, one: &TimeZone, two: &TimeZone) -> bool {
        match (one, two) {
            (TimeZone::Offset(one), TimeZone::Offset(two)) => one == two,
            (TimeZone::Named(one), TimeZone::Named(two)) => {
                if std::sync::Arc::ptr_eq(one, two) || one.name() == two.name() {
                    return true;
                }
                let primary = self.time_zones.canonicalize(one.name()).map(str::to_owned);
                primary.is_some() && self.time_zones.canonicalize(two.name()) == primary.as_deref()
            }
            _ => false,
        }
    }

    // --- Property bags --------------------------------------------------------------------

    /// `PrepareCalendarFields`: reads the properties in `keys` and, if the
    /// calendar has them, eras. Without `required` one of them must be there;
    /// else those in `required`.
    pub(super) fn calendar_fields(
        &mut self,
        calendar: Calendar,
        o: Object,
        keys: u16,
        required: Option<u16>,
    ) -> Result<Fields> {
        let mut fields = Fields::default();
        let mut any = false;
        let mut rest = calendar.with_extra_keys(keys);
        while rest != 0 {
            let index = rest.trailing_zeros() as usize;
            rest &= rest - 1;
            let bit = 1 << index;
            let value = self.get(o, self.temporal.keys[index])?;
            if value.is_undefined() {
                if required.is_some_and(|r| r & bit != 0) {
                    return self.throw_type(&format!("{} is required", key::NAMES[index]));
                }
                continue;
            }
            any = true;
            match bit {
                key::DAY => fields.day = Some(self.to_positive_integer_with_truncation(value)?),
                key::MONTH => fields.month = Some(self.to_positive_integer_with_truncation(value)?),
                key::YEAR => fields.year = Some(self.to_integer_with_truncation(value)?),
                key::ERA_YEAR => fields.era_year = Some(self.to_integer_with_truncation(value)?),
                key::ERA => fields.era = Some(self.to_string(value)?.to_rust_string()),
                key::MONTH_CODE => fields.month_code = Some(self.to_month_code(value)?),
                key::OFFSET => fields.offset = Some(self.to_offset(value)?),
                key::TIME_ZONE => fields.time_zone = Some(self.to_time_zone(value)?),
                time => {
                    let i = key::TIMES
                        .iter()
                        .position(|&t| t == time)
                        .expect("the last ones");
                    fields.time[i] = Some(self.to_integer_with_truncation(value)?);
                }
            }
        }
        if required.is_none() && !any {
            return self.throw_type("At least one recognized property is required");
        }
        Ok(fields)
    }

    /// `ParseMonthCode`
    fn to_month_code(&mut self, value: Value) -> Result<MonthCode> {
        let Some(s) = self.to_primitive(value, Hint::String)?.as_string() else {
            return self.throw_type("monthCode must be a string");
        };
        match MonthCode::parse(&ascii(s)) {
            Some(code) => Ok(code),
            None => self.throw_text("monthCode", s),
        }
    }

    /// `ToOffsetString`, as nanoseconds.
    fn to_offset(&mut self, value: Value) -> Result<i64> {
        let Some(s) = self.to_primitive(value, Hint::String)?.as_string() else {
            return self.throw_type("offset must be a string");
        };
        self.temporal(parse::parse_offset(&ascii(s)))
    }

    /// The argument of a `with` method: `IsPartialTemporalObject`, or throws.
    pub(super) fn partial_object(&mut self, value: Value) -> Result<Object> {
        let Some(o) = value.as_object() else {
            return self.throw_type("Argument must be an object");
        };
        if calendar_of(o).is_some() || o.data::<PlainTime>().is_some() {
            return self
                .throw_type("Argument must not be a Temporal object; use a `with...` method");
        }
        for name in [Name::Calendar, Name::TimeZone] {
            if !self.get(o, self.temporal.key(name))?.is_undefined() {
                let name = NAMES[name as usize];
                return self.throw_type(&format!("Argument must not have a property {name}"));
            }
        }
        Ok(o)
    }

    /// `InterpretTemporalDateTimeFields`
    pub(super) fn date_time_of_fields(
        &mut self,
        calendar: Calendar,
        fields: &Fields,
        overflow: Overflow,
    ) -> Result<IsoDateTime> {
        let date = self.temporal(calendar.date_from_fields(fields, overflow))?;
        let time = self.temporal(Time::regulate(fields.time(), overflow))?;
        Ok(date.at(time))
    }

    // --- Strings ------------------------------------------------------------------------------

    /// Parses a string and then reads `overflow`, which has no use but is
    /// checked. Other types throw.
    fn parsed<T>(
        &mut self,
        item: Value,
        goal: Goal,
        options: Value,
        then: impl FnOnce(&mut Runtime, &Parsed, Calendar) -> Result<T>,
    ) -> Result<T> {
        let Some(s) = item.as_string() else {
            return self.throw_type("Argument must be a string or an object");
        };
        let text = ascii(s);
        let Some(parsed) = parse::parse(&text, goal) else {
            return self.throw_text("ISO 8601 string", s);
        };
        // The time has no calendar, and does not look at one.
        let calendar = match goal {
            Goal::Time | Goal::Instant => Calendar::Iso,
            _ => self.annotated_calendar(&parsed, s)?,
        };
        self.check_overflow(options)?;
        then(self, &parsed, calendar)
    }

    fn check_overflow(&mut self, options: Value) -> Result<Overflow> {
        let options = self.temporal_options(options)?;
        self.overflow_option(options)
    }

    // --- The classes ----------------------------------------------------------------------------

    /// `ToTemporalInstant`
    pub(super) fn to_instant(&mut self, item: Value) -> Result<i128> {
        let mut item = item;
        if let Some(o) = item.as_object() {
            if let Some(instant) = o.data::<Instant>() {
                return Ok(instant.ns.get());
            }
            if let Some(zoned) = o.data::<ZonedDateTime>() {
                return Ok(zoned.ns.get());
            }
            item = self.to_primitive(item, Hint::String)?;
        }
        self.parsed(item, Goal::Instant, Value::UNDEFINED, |rt, parsed, _| {
            let offset = parsed.offset.map_or(0, |o| o.ns);
            let time = parsed.time.expect("instants have a time");
            let ns = parsed.date.at(time).epoch_ns() - offset as i128;
            rt.temporal(check_epoch_ns(ns))
        })
    }

    /// `ToTemporalDate`
    pub(super) fn to_plain_date(&mut self, item: Value, options: Value) -> Result<PlainDate> {
        let Some(o) = item.as_object() else {
            return self.parsed(item, Goal::DateTime, options, |rt, parsed, calendar| {
                let date = rt.temporal(parsed.date.check_limits())?;
                Ok(PlainDate { date, calendar })
            });
        };
        let known = o
            .data::<PlainDate>()
            .map(|d| *d)
            .or_else(|| {
                let d = o.data::<ZonedDateTime>()?;
                Some(PlainDate {
                    date: d.at().date,
                    calendar: d.calendar,
                })
            })
            .or_else(|| {
                let d = o.data::<PlainDateTime>()?;
                Some(PlainDate {
                    date: d.at.date,
                    calendar: d.calendar,
                })
            });
        if let Some(date) = known {
            self.check_overflow(options)?;
            return Ok(date);
        }
        let calendar = self.calendar_property(o)?;
        let fields = self.calendar_fields(calendar, o, key::DATE, Some(0))?;
        let overflow = self.check_overflow(options)?;
        let date = self.temporal(calendar.date_from_fields(&fields, overflow))?;
        Ok(PlainDate { date, calendar })
    }

    /// `ToTemporalDateTime`
    pub(super) fn to_plain_date_time(
        &mut self,
        item: Value,
        options: Value,
    ) -> Result<PlainDateTime> {
        let checked = |rt: &mut Runtime, at: IsoDateTime, calendar| {
            let at = rt.temporal(at.check_limits())?;
            Ok(PlainDateTime { at, calendar })
        };
        let Some(o) = item.as_object() else {
            return self.parsed(item, Goal::DateTime, options, |rt, parsed, calendar| {
                checked(
                    rt,
                    parsed.date.at(parsed.time.unwrap_or(Time::MIDNIGHT)),
                    calendar,
                )
            });
        };
        let known = o
            .data::<PlainDateTime>()
            .map(|d| *d)
            .or_else(|| {
                let d = o.data::<ZonedDateTime>()?;
                Some(PlainDateTime {
                    at: d.at(),
                    calendar: d.calendar,
                })
            })
            .or_else(|| {
                let d = o.data::<PlainDate>()?;
                Some(PlainDateTime {
                    at: d.date.at(Time::MIDNIGHT),
                    calendar: d.calendar,
                })
            });
        if let Some(d) = known {
            self.check_overflow(options)?;
            // Midnight of the first date is out of range.
            return checked(self, d.at, d.calendar);
        }
        let calendar = self.calendar_property(o)?;
        let fields = self.calendar_fields(calendar, o, key::DATE | key::TIME, Some(0))?;
        let overflow = self.check_overflow(options)?;
        let at = self.date_time_of_fields(calendar, &fields, overflow)?;
        checked(self, at, calendar)
    }

    /// `ToTemporalTime`
    pub(super) fn to_plain_time(&mut self, item: Value, options: Value) -> Result<Time> {
        let Some(o) = item.as_object() else {
            return self.parsed(item, Goal::Time, options, |_, parsed, _| {
                Ok(parsed.time.expect("the goal requires it"))
            });
        };
        let known = o
            .data::<PlainTime>()
            .map(|d| d.time)
            .or_else(|| o.data::<PlainDateTime>().map(|d| d.at.time))
            .or_else(|| o.data::<ZonedDateTime>().map(|d| d.at().time));
        if let Some(time) = known {
            self.check_overflow(options)?;
            return Ok(time);
        }
        // `ToTemporalTimeRecord` reads the same properties in the same order.
        let fields = self.calendar_fields(Calendar::Iso, o, key::TIME, None)?;
        let overflow = self.check_overflow(options)?;
        self.temporal(Time::regulate(fields.time(), overflow))
    }

    /// `ToTemporalYearMonth`
    pub(super) fn to_year_month(&mut self, item: Value, options: Value) -> Result<PlainYearMonth> {
        let Some(o) = item.as_object() else {
            return self.parsed(item, Goal::YearMonth, options, |rt, parsed, calendar| {
                if !parsed.date.is_month_within_limits() {
                    return rt.throw_range("Month is outside of the supported range");
                }
                rt.year_month_of(parsed.date, calendar)
            });
        };
        if let Some(d) = o.data::<PlainYearMonth>() {
            self.check_overflow(options)?;
            return Ok(*d);
        }
        let calendar = self.calendar_property(o)?;
        let keys = key::YEAR | key::MONTH | key::MONTH_CODE;
        let fields = self.calendar_fields(calendar, o, keys, Some(0))?;
        let overflow = self.check_overflow(options)?;
        let date = self.temporal(calendar.year_month_from_fields(&fields, overflow))?;
        Ok(PlainYearMonth { date, calendar })
    }

    /// The month a date is in.
    pub(super) fn year_month_of(
        &mut self,
        date: IsoDate,
        calendar: Calendar,
    ) -> Result<PlainYearMonth> {
        let fields = calendar.fields(date, FieldsKind::YearMonth);
        let date = self.temporal(calendar.year_month_from_fields(&fields, Overflow::Constrain))?;
        Ok(PlainYearMonth { date, calendar })
    }

    /// `ToTemporalMonthDay`
    pub(super) fn to_month_day(&mut self, item: Value, options: Value) -> Result<PlainMonthDay> {
        let Some(o) = item.as_object() else {
            return self.parsed(item, Goal::MonthDay, options, |rt, parsed, calendar| {
                if calendar == Calendar::Iso {
                    let date = IsoDate {
                        year: 1972,
                        ..parsed.date
                    };
                    return Ok(PlainMonthDay { date, calendar });
                }
                let date = rt.temporal(parsed.date.check_limits())?;
                rt.month_day_of(date, calendar)
            });
        };
        if let Some(d) = o.data::<PlainMonthDay>() {
            self.check_overflow(options)?;
            return Ok(*d);
        }
        let calendar = self.calendar_property(o)?;
        let fields = self.calendar_fields(calendar, o, key::DATE, Some(0))?;
        let overflow = self.check_overflow(options)?;
        let date = self.temporal(calendar.month_day_from_fields(&fields, overflow))?;
        Ok(PlainMonthDay { date, calendar })
    }

    /// The month and day of a date.
    pub(super) fn month_day_of(
        &mut self,
        date: IsoDate,
        calendar: Calendar,
    ) -> Result<PlainMonthDay> {
        let fields = calendar.fields(date, FieldsKind::MonthDay);
        let date = self.temporal(calendar.month_day_from_fields(&fields, Overflow::Constrain))?;
        Ok(PlainMonthDay { date, calendar })
    }

    /// `ToTemporalZonedDateTime`
    pub(super) fn to_zoned(&mut self, item: Value, options: Value) -> Result<ZonedDateTime> {
        let read = |rt: &mut Runtime| {
            let options = rt.temporal_options(options)?;
            let disambiguation = rt.disambiguation_option(options)?;
            let offset = rt.offset_option(options, OffsetOption::Reject)?;
            Ok((disambiguation, offset, rt.overflow_option(options)?))
        };
        let Some(o) = item.as_object() else {
            let Some(s) = item.as_string() else {
                return self.throw_type("Argument must be a string or an object");
            };
            let text = ascii(s);
            let Some(parsed) = parse::parse(&text, Goal::Zoned) else {
                return self.throw_text("ISO 8601 string with time zone", s);
            };
            let id = parsed.time_zone.and_then(parse::parse_zone_id);
            let zone = self.zone_of_id(id, s)?;
            let calendar = self.annotated_calendar(&parsed, s)?;
            let (disambiguation, option, _) = read(self)?;
            return self.zoned_of_parsed(&parsed, zone, calendar, disambiguation, option);
        };
        if let Some(d) = o.data::<ZonedDateTime>() {
            read(self)?;
            return Ok((*d).clone());
        }
        let calendar = self.calendar_property(o)?;
        let keys = key::DATE | key::TIME | key::OFFSET | key::TIME_ZONE;
        let mut fields = self.calendar_fields(calendar, o, keys, Some(key::TIME_ZONE))?;
        let zone = fields.time_zone.take().expect("required");
        let (disambiguation, option, overflow) = read(self)?;
        let at = self.date_time_of_fields(calendar, &fields, overflow)?;
        let behaviour = fields
            .offset
            .map_or(OffsetBehaviour::Wall, OffsetBehaviour::Option);
        let ns = zone.interpret(
            at.date,
            Some(at.time),
            behaviour,
            disambiguation,
            option,
            false,
        );
        let ns = EpochNs::new(self.temporal(ns)?);
        Ok(ZonedDateTime { ns, zone, calendar })
    }

    fn zoned_of_parsed(
        &mut self,
        parsed: &Parsed,
        zone: TimeZone,
        calendar: Calendar,
        disambiguation: Disambiguation,
        option: OffsetOption,
    ) -> Result<ZonedDateTime> {
        let behaviour = match parsed.offset {
            _ if parsed.utc => OffsetBehaviour::Exact,
            Some(offset) => OffsetBehaviour::Option(offset.ns),
            None => OffsetBehaviour::Wall,
        };
        // An offset without seconds may stand for one that has them.
        let match_minutes = parsed.offset.is_none_or(|o| !o.has_seconds);
        let (date, time) = (parsed.date, parsed.time);
        let ns = zone.interpret(date, time, behaviour, disambiguation, option, match_minutes);
        let ns = EpochNs::new(self.temporal(ns)?);
        Ok(ZonedDateTime { ns, zone, calendar })
    }

    /// `GetTemporalRelativeToOption`
    pub(super) fn relative_to_option(&mut self, options: Options) -> Result<RelativeTo> {
        let value = self.option(options, Name::RelativeTo)?;
        if value.is_undefined() {
            return Ok(RelativeTo::None);
        }
        let Some(o) = value.as_object() else {
            let Some(s) = value.as_string() else {
                return self.throw_type("relativeTo must be a string or an object");
            };
            let text = ascii(s);
            let parsed =
                parse::parse(&text, Goal::Zoned).or_else(|| parse::parse(&text, Goal::DateTime));
            let Some(parsed) = parsed else {
                return self.throw_text("ISO 8601 string", s);
            };
            let zone = match parsed.time_zone {
                Some(id) => Some(self.zone_of_id(parse::parse_zone_id(id), s)?),
                None => None,
            };
            let calendar = self.annotated_calendar(&parsed, s)?;
            let Some(zone) = zone else {
                let date = self.temporal(parsed.date.check_limits())?;
                return Ok(RelativeTo::Date(PlainDate { date, calendar }));
            };
            let (compatible, reject) = (Disambiguation::Compatible, OffsetOption::Reject);
            let zoned = self.zoned_of_parsed(&parsed, zone, calendar, compatible, reject)?;
            return Ok(RelativeTo::Zoned(zoned));
        };
        if let Some(d) = o.data::<ZonedDateTime>() {
            return Ok(RelativeTo::Zoned((*d).clone()));
        }
        if let Some(d) = o.data::<PlainDate>() {
            return Ok(RelativeTo::Date(*d));
        }
        if let Some(d) = o.data::<PlainDateTime>() {
            return Ok(RelativeTo::Date(PlainDate {
                date: d.at.date,
                calendar: d.calendar,
            }));
        }
        let calendar = self.calendar_property(o)?;
        let keys = key::DATE | key::TIME | key::OFFSET | key::TIME_ZONE;
        let mut fields = self.calendar_fields(calendar, o, keys, Some(0))?;
        let at = self.date_time_of_fields(calendar, &fields, Overflow::Constrain)?;
        let Some(zone) = fields.time_zone.take() else {
            return Ok(RelativeTo::Date(PlainDate {
                date: at.date,
                calendar,
            }));
        };
        let behaviour = fields
            .offset
            .map_or(OffsetBehaviour::Wall, OffsetBehaviour::Option);
        let (compatible, reject) = (Disambiguation::Compatible, OffsetOption::Reject);
        let ns = zone.interpret(at.date, Some(at.time), behaviour, compatible, reject, false);
        let ns = EpochNs::new(self.temporal(ns)?);
        Ok(RelativeTo::Zoned(ZonedDateTime { ns, zone, calendar }))
    }

    /// `ToTemporalDuration`
    pub(crate) fn to_duration(&mut self, item: Value) -> Result<opon_temporal::duration::Duration> {
        let Some(o) = item.as_object() else {
            let Some(s) = item.as_string() else {
                return self.throw_type("Duration must be a string or an object");
            };
            return self.temporal(parse::parse_duration(&ascii(s)));
        };
        if let Some(d) = o.data::<Duration>() {
            return Ok(d.value);
        }
        let fields = self.duration_fields(o, [0.0; 10])?;
        self.temporal(opon_temporal::duration::Duration::new(fields))
    }

    /// `ToTemporalPartialDurationRecord`, over some defaults.
    pub(super) fn duration_fields(&mut self, o: Object, defaults: [f64; 10]) -> Result<[f64; 10]> {
        /// Days, hours, microseconds and so on, as fields of a duration.
        const ORDER: [usize; 10] = [3, 4, 8, 7, 5, 1, 9, 6, 2, 0];
        let mut fields = defaults;
        let mut any = false;
        for (i, field) in ORDER.into_iter().enumerate() {
            let value = self.get(o, self.temporal.keys[Name::Days as usize + i])?;
            if !value.is_undefined() {
                any = true;
                fields[field] = self.to_integer_if_integral(value)?;
            }
        }
        if !any {
            return self.throw_type("At least one duration field is required");
        }
        Ok(fields)
    }
}
