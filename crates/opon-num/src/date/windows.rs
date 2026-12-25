//! The time zone that Windows is set to.

use super::builtin;

/// `DYNAMIC_TIME_ZONE_INFORMATION`
#[repr(C)]
struct Information {
    /// Minutes behind UTC.
    bias: i32,
    standard_name: [u16; 32],
    standard_date: [u16; 8],
    standard_bias: i32,
    daylight_name: [u16; 32],
    daylight_date: [u16; 8],
    daylight_bias: i32,
    key: [u16; 128],
    /// "Adjust for daylight saving time automatically" is off.
    is_fixed: u8,
}
const _: () = assert!(size_of::<Information>() == 432);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetDynamicTimeZoneInformation(to: *mut Information) -> u32;
    fn GetUserGeoID(class: u32) -> i32;
    fn GetGeoInfoW(location: i32, what: u32, to: *mut u16, len: i32, language: u16) -> i32;
}

pub enum System {
    /// An identifier of IANA.
    Named(&'static str),
    /// Minutes ahead of UTC, all year.
    Fixed(i32),
}

pub fn system() -> Option<System> {
    const INVALID: u32 = u32::MAX;
    let mut info = std::mem::MaybeUninit::<Information>::zeroed();
    // SAFETY: room for the result, and all zeros are a value of it.
    let info = unsafe {
        if GetDynamicTimeZoneInformation(info.as_mut_ptr()) == INVALID {
            return None;
        }
        info.assume_init()
    };
    let end = info.key.iter().position(|&c| c == 0);
    let key = String::from_utf16_lossy(&info.key[..end.unwrap_or(info.key.len())]);
    Some(match builtin::of_windows(&key, country()) {
        Some(name) if info.is_fixed == 0 || !has_changes(name) => System::Named(name),
        // Without the changes that a zone of IANA has, or not known there.
        _ => System::Fixed(-(info.bias + info.standard_bias)),
    })
}

/// Whether a zone changes its clocks these days.
fn has_changes(name: &str) -> bool {
    let zone = builtin::zone(&name.to_ascii_lowercase(), name);
    zone.is_some_and(|zone| zone.has_rule())
}

/// Where the user says to be, for zones that have a name in each country.
fn country() -> Option<[u8; 2]> {
    const NATION: u32 = 16;
    const ISO_3166: u32 = 4;
    let mut text = [0; 8];
    // SAFETY: room for as much as it says.
    let len = unsafe { GetGeoInfoW(GetUserGeoID(NATION), ISO_3166, text.as_mut_ptr(), 8, 0) };
    // With the zero at the end.
    (len == 3).then_some([text[0] as u8, text[1] as u8])
}
