//! The part of `Intl` that needs no JavaScript engine: locale data from CLDR,
//! language tags and formatting.
//!
//! There is no global state: whoever formats owns a [`data::Store`], which
//! unpacks data when it is first asked for.
//!
//! # Data
//!
//! `data/` is made from the JSON distribution of CLDR by `tools/generate.py`,
//! which says at its top what it needs. It is compiled in, compressed, so
//! building needs neither Python nor a network.
//!
//! By default there is data for the locales that CLDR rates as having "modern"
//! coverage, with their regional variants: 430 of 766, listed in
//! `data/locales.txt`. The feature `full-locales` has all of them, for another
//! megabyte. Plural rules, likely subtags, time zones and collation are always
//! complete.
//!
//! Collation and segmentation are ICU4X's, with its data. The feature
//! `dictionaries` adds the word lists for languages written without spaces.
//!
//! The output is compared with that of Node.js, which has ICU. Where the
//! specification leaves a choice, this crate does what ICU and V8 do.
//!
//! The license of the data requires a notice: see `THIRD-PARTY.md`.

pub mod collate;
pub mod data;
pub mod date;
pub mod decimal;
pub mod duration;
pub mod list;
mod lzma;
pub mod names;
pub mod number;
pub mod parts;
pub mod pattern;
pub mod plural;
pub mod relative;
pub mod segment;
pub mod tag;
pub mod zone_names;
