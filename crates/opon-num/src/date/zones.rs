//! The time zones of the system: finding, naming and caching them. Those in the
//! program itself (`builtin`) stand in for what the system does not have: its
//! own come first, as they may be newer.

use super::builtin;
use super::zone::{LocalOffsets, Period, Zone};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// On Windows only `$TZDIR`: anybody could make such directories there.
#[cfg(windows)]
const ROOTS: [&str; 0] = [];
#[cfg(not(windows))]
const ROOTS: [&str; 4] = [
    "/usr/share/zoneinfo",
    "/usr/lib/zoneinfo",
    "/usr/share/lib/zoneinfo",
    "/etc/zoneinfo",
];

/// Old names whose links lead to another country, and the names that they have
/// in their own: links stay in their country (ECMA-402, 6.5.1), which the files
/// do not say. Debian's files have most of these, IANA's own do not.
const STAY: [(&str, &str); 10] = [
    ("Africa/Asmera", "Africa/Asmara"),
    ("Africa/Timbuktu", "Africa/Bamako"),
    ("America/Coral_Harbour", "America/Atikokan"),
    ("America/Virgin", "America/St_Thomas"),
    ("Antarctica/South_Pole", "Antarctica/McMurdo"),
    ("Atlantic/Jan_Mayen", "Arctic/Longyearbyen"),
    ("Iceland", "Atlantic/Reykjavik"),
    ("Pacific/Ponape", "Pacific/Pohnpei"),
    ("Pacific/Truk", "Pacific/Chuuk"),
    ("Pacific/Yap", "Pacific/Chuuk"),
];

/// The time zone state of a runtime. Nothing is read before it is needed.
#[derive(Default)]
pub struct TimeZones {
    /// None inside if there is none.
    root: Option<Option<PathBuf>>,
    /// By lower-case name.
    loaded: HashMap<Box<str>, Arc<Zone>>,
    index: Option<Index>,
    local: Option<Local>,
}

/// The local zone with the last answers it gave.
struct Local {
    zone: Arc<Zone>,
    /// For instants.
    utc: Period,
    /// A range of local seconds that certainly has one offset.
    range: (i64, i64),
    offset: i32,
}

/// Every known name.
#[derive(Default)]
struct Index {
    /// Lower-case name to its proper spelling and primary identifier.
    names: BTreeMap<Box<str>, (Box<str>, Box<str>)>,
    primary: Vec<Box<str>>,
}

fn find_root() -> Option<PathBuf> {
    let from_env = std::env::var_os("TZDIR").map(PathBuf::from);
    from_env
        .into_iter()
        .chain(ROOTS.iter().map(PathBuf::from))
        .find(|p| p.is_dir())
}

/// Whether a name may become part of a path: no way out of the directory.
fn is_safe(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 100
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_+-/".contains(&c))
        && !name.starts_with('/')
}

impl Index {
    fn new(root: &Path) -> Self {
        let mut zones: Vec<String> = Vec::new();
        let mut links: Vec<(String, String)> = Vec::new();
        if let Ok(text) = std::fs::read_to_string(root.join("tzdata.zi")) {
            for line in text.lines() {
                let mut words = line.split(' ');
                match (words.next(), words.next(), words.next()) {
                    (Some("Z"), Some(name), _) => zones.push(name.into()),
                    (Some("L"), Some(target), Some(name)) => {
                        links.push((name.into(), target.into()))
                    }
                    _ => {}
                }
            }
        }
        if zones.is_empty() {
            walk(root, "", &mut zones, &mut links);
        }
        // Links that stand for a place in the geographic table are primary
        // names of their own (ECMA-402, 6.5.1).
        let table = std::fs::read_to_string(root.join("zone.tab")).unwrap_or_default();
        let places: std::collections::HashSet<&str> = table
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| l.split('\t').nth(2))
            .collect();
        let targets: HashMap<&str, &str> = links
            .iter()
            .filter(|(name, _)| !places.contains(name.as_str()))
            .map(|(name, target)| (name.as_str(), target.as_str()))
            .collect();
        let resolve = |name: &str| -> Box<str> {
            let stays = STAY.iter().find(|(old, _)| *old == name);
            if let Some((_, new)) = stays.filter(|(_, new)| places.contains(new)) {
                return (*new).into();
            }
            let mut name = name;
            // Bounded, in case of a cycle in a broken file.
            for _ in 0..8 {
                match targets.get(name) {
                    Some(target) => name = target,
                    None => break,
                }
            }
            match name {
                "Etc/UTC" | "Etc/GMT" | "GMT" | "Etc/UCT" => "UTC".into(),
                _ => name.into(),
            }
        };
        let mut index = Self::default();
        let all = zones.iter().chain(links.iter().map(|(name, _)| name));
        for name in all.filter(|n| *n != "Factory") {
            let key = name.to_ascii_lowercase().into();
            index
                .names
                .insert(key, (name.as_str().into(), resolve(name)));
        }
        index
            .names
            .insert("utc".into(), ("UTC".into(), "UTC".into()));
        index.primary = index.names.values().map(|(_, p)| p.clone()).collect();
        index.primary.sort();
        index.primary.dedup();
        if index.primary.len() < 100 {
            // Not a set of zones, but a few files. Zones that are not here are
            // looked for in the program.
            index.primary.clear();
        }
        index
    }
}

/// Without `tzdata.zi`: files are zones, symbolic links are links.
fn walk(root: &Path, prefix: &str, zones: &mut Vec<String>, links: &mut Vec<(String, String)>) {
    let Ok(entries) = std::fs::read_dir(root.join(prefix)) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if prefix.is_empty() && !name.starts_with(|c: char| c.is_ascii_uppercase()) {
            // posix/, right/, posixrules, localtime, tables.
            continue;
        }
        let name = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if kind.is_dir() {
            walk(root, &name, zones, links);
        } else if kind.is_symlink() {
            let target = std::fs::canonicalize(root.join(&name)).ok();
            let base = std::fs::canonicalize(root).ok();
            if let (Some(target), Some(base)) = (target, base)
                && let Ok(target) = target.strip_prefix(base)
                && let Some(target) = target.to_str()
            {
                links.push((name, target.to_owned()));
            }
        } else if starts_as_tzif(&root.join(&name)) {
            zones.push(name);
        }
    }
}

fn starts_as_tzif(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0; 4];
    std::fs::File::open(path)
        .is_ok_and(|mut f| f.read_exact(&mut magic).is_ok() && &magic == b"TZif")
}

impl TimeZones {
    /// Uses `$TZDIR` or the usual system directories.
    pub fn new() -> Self {
        Self::default()
    }

    /// Uses the compiled zone files below `root`.
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(Some(root.into())),
            ..Self::default()
        }
    }

    fn root(&mut self) -> Option<&Path> {
        self.root.get_or_insert_with(find_root).as_deref()
    }

    fn index(&mut self) -> &mut Index {
        if self.index.is_none() {
            self.index = Some(self.root().map(Index::new).unwrap_or_default());
        }
        self.index.get_or_insert_with(Index::default)
    }

    /// The primary identifiers of all zones, sorted.
    pub fn available(&mut self) -> &[Box<str>] {
        let index = self.index();
        if index.primary.is_empty() {
            index.primary = builtin::all_primary().map(Box::from).collect();
            index.primary.sort();
            index.primary.dedup();
        }
        &index.primary
    }

    /// The identifier in its proper case, for any known name.
    pub fn normalize(&mut self, name: &str) -> Option<&str> {
        self.names(name).map(|n| n.0)
    }

    /// The primary identifier a name stands for: `Asia/Calcutta` gives
    /// `Asia/Kolkata`, and every name of UTC gives `UTC`.
    pub fn canonicalize(&mut self, name: &str) -> Option<&str> {
        self.names(name).map(|n| n.1)
    }

    /// The proper spelling of a name, and its primary identifier.
    fn names(&mut self, name: &str) -> Option<(&str, &str)> {
        let key = name.to_ascii_lowercase();
        let found = self.index().names.get(key.as_str());
        found
            .map(|(proper, primary)| (&**proper, &**primary))
            .or_else(|| builtin::names(&key))
    }

    /// The zone of an identifier, in any case.
    pub fn get(&mut self, name: &str) -> Option<Arc<Zone>> {
        let key = name.to_ascii_lowercase();
        if let Some(zone) = self.loaded.get(key.as_str()) {
            return Some(zone.clone());
        }
        let proper = self.normalize(name)?.to_owned();
        let zone = if proper == "UTC" {
            Zone::utc()
        } else if let Some(zone) = self.load(&proper, &proper) {
            zone
        } else {
            // Distributions may list old names without shipping their files.
            let target = self.canonicalize(name)?.to_owned();
            if target == "UTC" {
                Zone::fixed(&proper, 0, "UTC")
            } else if let Some(zone) = self.load(&proper, &target) {
                zone
            } else {
                builtin::zone(&key, &proper)?
            }
        };
        let zone = Arc::new(zone);
        self.loaded.insert(key.into(), zone.clone());
        Some(zone)
    }

    /// Reads the zone file `file` for the identifier `name`.
    fn load(&mut self, name: &str, file: &str) -> Option<Zone> {
        if !is_safe(file) {
            return None;
        }
        let data = std::fs::read(self.root()?.join(file)).ok()?;
        Zone::from_tzif(name, &data)
    }

    /// The local zone: that of `$TZ`, else of the system, else UTC.
    pub fn local(&mut self) -> Arc<Zone> {
        self.local_state().zone.clone()
    }

    /// The local zone under its primary identifier, which is what `Intl` and
    /// `Temporal` have to call it (ECMA-262, `SystemTimeZoneIdentifier`): many
    /// servers are set to `Etc/UTC`, and that is `UTC`.
    pub fn local_primary(&mut self) -> Arc<Zone> {
        let local = self.local();
        let primary = match self.canonicalize(local.name()) {
            Some(primary) if primary != local.name() => primary.to_owned(),
            _ => return local,
        };
        self.get(&primary).unwrap_or(local)
    }

    fn local_state(&mut self) -> &mut Local {
        if self.local.is_none() {
            let zone = match std::env::var("TZ") {
                Ok(tz) => self.resolve_tz(&tz),
                Err(_) => self.system_zone(),
            };
            self.set_local(zone.unwrap_or_else(|| Arc::new(Zone::utc())));
        }
        // Set just above; the fallback is never built.
        self.local
            .get_or_insert_with(|| Local::new(Arc::new(Zone::utc())))
    }

    /// Overrides the local zone.
    pub fn set_local(&mut self, zone: Arc<Zone>) {
        self.local = Some(Local::new(zone));
    }

    /// Forgets the local zone, so that the environment is consulted again.
    pub fn reset_local(&mut self) {
        self.local = None;
    }

    /// The meaning of a `TZ` value: a name, a path or a POSIX rule.
    pub fn resolve_tz(&mut self, tz: &str) -> Option<Arc<Zone>> {
        let tz = tz.strip_prefix(':').unwrap_or(tz);
        if tz.is_empty() {
            return Some(Arc::new(Zone::utc()));
        }
        if tz.starts_with('/') {
            let data = std::fs::read(tz).ok()?;
            let name = self.name_of_path(Path::new(tz)).unwrap_or("UTC".into());
            return Zone::from_tzif(&name, &data).map(Arc::new);
        }
        // Names like EST5EDT are files as well as rules; files know history.
        self.get(tz)
            .or_else(|| Zone::from_posix(tz, tz).map(Arc::new))
    }

    #[cfg(windows)]
    fn system_zone(&mut self) -> Option<Arc<Zone>> {
        use super::windows::{System, system};
        let minutes = match system()? {
            System::Named(name) => return self.get(name),
            System::Fixed(minutes) => minutes,
        };
        // An offset is an identifier too.
        let sign = if minutes < 0 { '-' } else { '+' };
        let (hours, rest) = (minutes.abs() / 60, minutes.abs() % 60);
        let name = format!("{sign}{hours:02}:{rest:02}");
        Some(Arc::new(match minutes {
            0 => Zone::utc(),
            _ => Zone::fixed(&name, minutes * 60, &name),
        }))
    }

    #[cfg(not(windows))]
    fn system_zone(&mut self) -> Option<Arc<Zone>> {
        let path = Path::new("/etc/localtime");
        let linked = std::fs::canonicalize(path)
            .ok()
            .and_then(|p| self.name_of_path(&p))
            // A link may itself lead to an alias; the first step is the name
            // the administrator chose.
            .or_else(|| {
                std::fs::read_link(path)
                    .ok()
                    .and_then(|p| self.name_of_path(&p))
            });
        let direct = std::fs::read_link(path)
            .ok()
            .and_then(|p| self.name_of_path(&p));
        if let Some(name) = direct.or(linked)
            && let Some(zone) = self.get(&name)
        {
            return Some(zone);
        }
        let named = std::fs::read_to_string("/etc/timezone").unwrap_or_default();
        let name = named.trim();
        match std::fs::read(path) {
            Ok(data) => {
                let name = self.normalize(name).unwrap_or("UTC").to_owned();
                Zone::from_tzif(&name, &data).map(Arc::new)
            }
            Err(_) => self.get(name),
        }
    }

    /// `Europe/London` from `/usr/share/zoneinfo/Europe/London`.
    fn name_of_path(&mut self, path: &Path) -> Option<String> {
        let text = path.to_str()?;
        let (_, name) = text.rsplit_once("zoneinfo/")?;
        self.normalize(name).map(str::to_owned)
    }

    /// The local period around an instant, in seconds since the epoch.
    #[inline]
    pub fn local_period(&mut self, seconds: i64) -> Period {
        let local = match &mut self.local {
            Some(local) => local,
            None => self.local_state(),
        };
        if !local.utc.contains(seconds) {
            local.utc = local.zone.period(seconds);
        }
        local.utc
    }

    /// Milliseconds the local zone is ahead of UTC at a time value.
    #[inline]
    pub fn local_offset(&mut self, time: i64) -> i64 {
        self.local_period(time.div_euclid(1000)).offset as i64 * 1000
    }

    /// `UTC(t)`: the time value of a local time. A time skipped or repeated
    /// is taken with the offset before the transition.
    #[inline]
    pub fn utc_from_local(&mut self, time: i64) -> i64 {
        let local = match &mut self.local {
            Some(local) => local,
            None => self.local_state(),
        };
        let seconds = time.div_euclid(1000);
        if !(local.range.0 <= seconds && seconds < local.range.1) {
            local.find(seconds);
        }
        time - local.offset as i64 * 1000
    }
}

impl Local {
    fn new(zone: Arc<Zone>) -> Self {
        let mut local = Self {
            utc: zone.period(0),
            zone,
            range: (0, 0),
            offset: 0,
        };
        local.find(0);
        local
    }

    fn find(&mut self, seconds: i64) {
        self.offset = match self.zone.local_offsets(seconds) {
            LocalOffsets::One(o) | LocalOffsets::Two(o, _) | LocalOffsets::None(o, _) => o,
        };
        let p = self.zone.period(seconds - self.offset as i64);
        // Two days inside a period no other offset can apply.
        const MARGIN: i64 = 2 * 86_400;
        let range = (p.start.saturating_add(MARGIN), p.end.saturating_sub(MARGIN));
        self.range = if range.0 <= seconds && seconds < range.1 {
            range
        } else {
            (seconds, seconds + 1)
        };
    }
}
