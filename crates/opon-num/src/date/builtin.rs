//! The time zones of IANA in the program itself, for systems without files of
//! them: Windows, and small images of Linux. `tools/zones.py` makes them and
//! explains the format.

use super::zone::{Packed, Zone};
use std::sync::OnceLock;

static DATA: &[u8] = include_bytes!("zones.bin");

struct Builtin {
    /// By their lower-case form.
    names: Vec<Name>,
    windows: Vec<Windows>,
    /// Each zone's.
    zones: Vec<&'static [u8]>,
    #[cfg(test)]
    version: &'static str,
}

struct Name {
    text: &'static str,
    zone: u16,
    primary: u16,
}

/// What Windows calls a zone.
struct Windows {
    key: &'static str,
    default: u16,
    /// Where another zone has the same time: a country and its zone.
    countries: Vec<([u8; 2], u16)>,
}

fn builtin() -> &'static Builtin {
    static READ: OnceLock<Builtin> = OnceLock::new();
    READ.get_or_init(|| read().expect("made by our own tool"))
}

fn read() -> Option<Builtin> {
    let mut p = Packed(DATA);
    let _version = p.text()?;
    let lengths: Vec<usize> = (0..p.number()?)
        .map(|_| p.number())
        .collect::<Option<_>>()?;
    let mut names = Vec::with_capacity(600);
    for text in p.text()?.split_terminator('\n') {
        names.push(Name {
            text,
            zone: 0,
            primary: 0,
        });
    }
    for name in &mut names {
        name.zone = p.number()? as u16;
        name.primary = p.number()? as u16;
    }
    let mut windows = Vec::new();
    for _ in 0..p.number()? {
        let (key, default) = (p.text()?, p.number()? as u16);
        let mut countries = Vec::new();
        for _ in 0..p.number()? {
            let country = p.bytes(2)?.try_into().ok()?;
            countries.push((country, p.number()? as u16));
        }
        windows.push(Windows {
            key,
            default,
            countries,
        });
    }
    let zones = lengths
        .into_iter()
        .map(|n| p.bytes(n))
        .collect::<Option<_>>()?;
    Some(Builtin {
        names,
        windows,
        zones,
        #[cfg(test)]
        version: _version,
    })
}

/// `key` is in lower case.
fn find(key: &str) -> Option<&'static Name> {
    let names = &builtin().names;
    let at = names.binary_search_by(|n| {
        let lower = n.text.bytes().map(|c| c.to_ascii_lowercase());
        lower.cmp(key.bytes())
    });
    Some(&names[at.ok()?])
}

/// A lower-case name in its proper case, and its primary identifier.
pub fn names(key: &str) -> Option<(&'static str, &'static str)> {
    let name = find(key)?;
    let primary = &builtin().names[name.primary as usize];
    Some((name.text, primary.text))
}

/// The zone of a lower-case name, under the identifier `name`.
pub fn zone(key: &str, name: &str) -> Option<Zone> {
    Zone::from_packed(name, builtin().zones[find(key)?.zone as usize])
}

/// The primary identifiers of all zones, in no order and more than once.
pub fn all_primary() -> impl Iterator<Item = &'static str> {
    let names = &builtin().names;
    names.iter().map(|n| names[n.primary as usize].text)
}

/// The identifier for a zone of Windows in a country, such as `AT`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn of_windows(key: &str, country: Option<[u8; 2]>) -> Option<&'static str> {
    let all = builtin();
    let zone = all.windows.iter().find(|w| w.key == key)?;
    let own = zone.countries.iter().find(|c| Some(c.0) == country);
    let name = own.map_or(zone.default, |c| c.1);
    Some(all.names[name as usize].text)
}

/// The release of IANA's data, such as `2026f`.
#[cfg(test)]
pub fn version() -> &'static str {
    builtin().version
}
