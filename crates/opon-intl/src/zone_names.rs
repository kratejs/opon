//! Names of time zones.

use crate::data::{LocaleTable, Section, Store, Table};
use crate::names::Names;
use crate::number::{DigitSet, Width};
use crate::tag::LanguageId;
use opon_num::date::{Period, TimeZones, Zone};
use std::sync::{Arc, Mutex};

/// The forms of the option `timeZoneName`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Style {
    Short,
    Long,
    ShortOffset,
    LongOffset,
    ShortGeneric,
    LongGeneric,
}

/// A zone to format in.
#[derive(Clone, Debug)]
pub enum TimeZone {
    /// Seconds ahead of UTC.
    Offset(i32),
    Named(Arc<Zone>),
}

impl TimeZone {
    /// Seconds ahead of UTC at a time in seconds since the epoch.
    pub fn offset(&self, seconds: i64) -> i32 {
        match self {
            TimeZone::Offset(offset) => *offset,
            TimeZone::Named(zone) => zone.period(seconds).offset,
        }
    }
}

/// Kinds of names, as places in the data after the city.
const GENERIC: usize = 0;
const STANDARD: usize = 1;
const DAYLIGHT: usize = 2;

/// Everything needed to name one zone in one locale.
pub struct ZoneNames {
    style: Style,
    zone: TimeZone,
    table: LocaleTable,
    zones: Table,
    names: Arc<Names>,
    digits: DigitSet,
    /// The identifier CLDR uses, which is often an older one.
    id: String,
    /// The region of the locale.
    region: String,
    /// The reference zone looked at last.
    golden: Mutex<Option<(String, Option<Arc<Zone>>)>>,
}

/// CLDR's identifier for a zone.
fn cldr_id(zones: &Table, name: &str) -> String {
    let all = zones.with_prefix("b.").map(|(_, names)| names);
    let found = all
        .into_iter()
        .find(|names| names.split(' ').any(|n| n == name));
    found
        .and_then(|names| names.split(' ').next())
        .unwrap_or(name)
        .to_owned()
}

impl ZoneNames {
    pub fn new(
        store: &mut Store,
        locale: &str,
        digits: DigitSet,
        zone: TimeZone,
        style: Style,
    ) -> Self {
        let zones = store.zones();
        let id = match &zone {
            TimeZone::Offset(_) => String::new(),
            TimeZone::Named(zone) => cldr_id(&zones, zone.name()),
        };
        let mut language = LanguageId::parse(locale).unwrap_or_default();
        language.maximize(store);
        ZoneNames {
            style,
            zone,
            table: store.table(locale, Section::Zones),
            zones,
            names: Arc::new(Names::new(store, locale, Width::Long)),
            digits,
            id,
            region: language.region.unwrap_or_else(|| "001".to_owned()),
            golden: Mutex::default(),
        }
    }

    fn format_part(&self, i: usize) -> &str {
        self.table.part("f", i).unwrap_or(match i {
            0 => "+HH:mm;-HH:mm",
            1 => "GMT{0}",
            2 => "GMT",
            6 => "{1} ({0})",
            _ => "{0}",
        })
    }

    /// "GMT+1" or "GMT+01:00".
    fn offset(&self, offset: i32, is_long: bool) -> String {
        let both = self.format_part(0);
        let (positive, negative) = both.split_once(';').unwrap_or((both, both));
        let pattern = if offset < 0 { negative } else { positive };
        let seconds = offset.unsigned_abs();
        let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
        let mut out = String::new();
        let mut rest = pattern;
        while let Some(c) = rest.chars().next() {
            let count = rest.chars().take_while(|&d| d == c).count();
            match c {
                'H' => {
                    self.digits
                        .push_number(&mut out, hour as u64, if is_long { 2 } else { 1 });
                    rest = &rest[count..];
                    if !is_long && minute == 0 && second == 0 {
                        // Nothing after the hours, not even marks.
                        break;
                    }
                    continue;
                }
                'm' => {
                    self.digits.push_number(&mut out, minute as u64, 2);
                    if second != 0 {
                        let separator = pattern
                            .trim_end_matches('m')
                            .chars()
                            .next_back()
                            .unwrap_or(':');
                        out.push(separator);
                        self.digits.push_number(&mut out, second as u64, 2);
                    }
                    rest = &rest[count..];
                    continue;
                }
                _ => out.push(c),
            }
            rest = &rest[c.len_utf8()..];
        }
        self.format_part(1).replace("{0}", &out)
    }

    /// The metazone a zone is in at a time in seconds.
    fn metazone(&self, seconds: i64) -> Option<&str> {
        let uses = self.zones.get(&format!("z.{}", self.id))?;
        let mut found = None;
        for part in uses.split(';') {
            let (start, name) = part.split_once(' ')?;
            if !start.is_empty() && start.parse::<i64>().ok()? * 60 > seconds {
                break;
            }
            found = Some(name);
        }
        found.filter(|&name| name != "-")
    }

    /// A name from the data of the zone itself.
    fn own_name(&self, is_long: bool, kind: usize) -> Option<&str> {
        let i = 1 + kind + if is_long { 0 } else { 3 };
        self.table.part(&format!("z.{}", self.id), i)
    }
    fn meta_name(&self, metazone: &str, is_long: bool, kind: usize) -> Option<&str> {
        let i = kind + if is_long { 0 } else { 3 };
        self.table.part(&format!("m.{metazone}"), i)
    }

    /// The city a zone is named after.
    fn city(&self) -> String {
        let own = self
            .table
            .part(&format!("z.{}", self.id), 0)
            .map(str::to_owned);
        own.unwrap_or_else(|| {
            self.id
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .replace('_', " ")
        })
    }

    /// The country the zone is in, if it is the only or most important one
    /// there.
    fn country(&self) -> Option<&str> {
        let matches = |zone: &str| zone == self.id || cldr_id(&self.zones, zone) == self.id;
        let regions = self.zones.with_prefix("c.");
        let mut found = None;
        for (region, zones) in regions {
            if zones.split(' ').any(matches) {
                let is_only = !zones.contains(' ');
                let is_primary = || self.zones.get(&format!("q.{region}")).is_some_and(matches);
                found = (is_only || is_primary()).then_some(region);
                break;
            }
        }
        found
    }

    /// "Germany Time"
    fn location(&self) -> Option<String> {
        if self.id.starts_with("Etc/") || !self.id.contains('/') {
            return None;
        }
        let country = self
            .country()
            .map(|c| self.names.region(c).unwrap_or(c).to_owned());
        Some(
            self.format_part(3)
                .replace("{0}", &country.unwrap_or_else(|| self.city())),
        )
    }

    /// A name for all of the year.
    fn generic(&self, zone: &Zone, period: &Period, seconds: i64, is_long: bool) -> Option<String> {
        if let Some(name) = self.own_name(is_long, GENERIC) {
            return Some(name.to_owned());
        }
        if let Some(metazone) = self.metazone(seconds) {
            let generic = self.meta_name(metazone, is_long, GENERIC);
            // Where clocks do not change around that time, people use the
            // name of standard time.
            const RANGE: i64 = 184 * 86_400;
            let changes = period.dst
                || period.start > seconds - RANGE && zone.period(period.start - 1).dst
                || period.end < seconds + RANGE && zone.period(period.end).dst;
            if !changes {
                let standard = self.own_name(is_long, STANDARD);
                let standard = standard.or_else(|| self.meta_name(metazone, is_long, STANDARD));
                if let Some(standard) = standard
                    && !generic.is_some_and(|g| g.eq_ignore_ascii_case(standard))
                {
                    return Some(standard.to_owned());
                }
            }
            if let Some(generic) = generic {
                let golden = self.zones.get(&format!("g.{metazone}.{}", self.region));
                let golden = golden.or_else(|| self.zones.get(&format!("g.{metazone}.001")));
                if golden.is_none_or(|golden| golden == self.id) {
                    return Some(generic.to_owned());
                }
                // Names of other places in the same metazone are the same
                // unless their clocks differ.
                let same = golden.is_some_and(|golden| self.has_offset_of(golden, period, seconds));
                if same {
                    return Some(generic.to_owned());
                }
                let place = self
                    .country()
                    .map(|c| self.names.region(c).unwrap_or(c).to_owned());
                let place = place.unwrap_or_else(|| self.city());
                return Some(
                    self.format_part(6)
                        .replace("{1}", generic)
                        .replace("{0}", &place),
                );
            }
        }
        self.location()
    }

    /// Whether clocks in the reference zone of the metazone show the same.
    fn has_offset_of(&self, golden: &str, period: &Period, seconds: i64) -> bool {
        let mut last = self.golden.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_ref().is_none_or(|(name, _)| name != golden) {
            *last = Some((golden.to_owned(), TimeZones::new().get(golden)));
        }
        let zone = last.as_ref().and_then(|(_, zone)| zone.as_ref());
        zone.is_none_or(|zone| zone.period(seconds).offset == period.offset)
    }

    /// The name at a time in seconds since the epoch.
    pub fn format(&self, seconds: i64) -> String {
        let is_long = matches!(
            self.style,
            Style::Long | Style::LongOffset | Style::LongGeneric
        );
        let zone = match &self.zone {
            TimeZone::Offset(0) if matches!(self.style, Style::Short | Style::Long) => {
                return self.format_part(2).to_owned();
            }
            TimeZone::Offset(offset) => return self.offset(*offset, is_long),
            TimeZone::Named(zone) => zone,
        };
        let period = zone.period(seconds);
        let found = match self.style {
            Style::ShortOffset | Style::LongOffset => None,
            Style::ShortGeneric | Style::LongGeneric => {
                self.generic(zone, &period, seconds, is_long)
            }
            Style::Short | Style::Long => {
                let kind = if period.dst { DAYLIGHT } else { STANDARD };
                let own = self.own_name(is_long, kind).map(str::to_owned);
                own.or_else(|| {
                    let metazone = self.metazone(seconds)?;
                    self.meta_name(metazone, is_long, kind).map(str::to_owned)
                })
            }
        };
        found.unwrap_or_else(|| self.offset(period.offset, is_long))
    }
}
