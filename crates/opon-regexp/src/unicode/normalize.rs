//! Unicode normalisation forms.

use super::{code_points, push_code_point, tables};

/// A normalisation form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

impl Form {
    fn composes(self) -> bool {
        matches!(self, Form::Nfc | Form::Nfkc)
    }

    fn compat(self) -> bool {
        matches!(self, Form::Nfkc | Form::Nfkd)
    }

    /// Text below this is in this form: nothing there decomposes, composes
    /// with what precedes it, or reorders.
    fn inert_below(self) -> u16 {
        match self {
            Form::Nfc => 0x300,
            Form::Nfd => 0xC0,
            Form::Nfkc | Form::Nfkd => 0xA0,
        }
    }
}

const S: u32 = 0xAC00;
const L: u32 = 0x1100;
const V: u32 = 0x1161;
const T: u32 = 0x11A7;
const S_COUNT: u32 = 11172;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;

/// Canonical_Combining_Class.
pub fn combining_class(c: u32) -> u8 {
    if c < 0x300 {
        return 0;
    }
    let i = tables::COMBINING_CLASS.partition_point(|r| r.1 < c);
    match tables::COMBINING_CLASS.get(i) {
        Some(&(first, _, class)) if first <= c => class,
        _ => 0,
    }
}

fn decompose(c: u32, compat: bool, mut push: impl FnMut(u32)) {
    if c < 0xA0 {
        return push(c);
    }
    if (S..S + S_COUNT).contains(&c) {
        let i = c - S;
        push(L + i / (V_COUNT * T_COUNT));
        push(V + i / T_COUNT % V_COUNT);
        if !i.is_multiple_of(T_COUNT) {
            push(T + i % T_COUNT);
        }
        return;
    }
    let find = |table: &[(u32, u16, u8)]| {
        let i = table.binary_search_by_key(&c, |e| e.0).ok()?;
        let at = usize::from(table[i].1);
        Some(&tables::DECOMPOSED[at..at + usize::from(table[i].2)])
    };
    let found = if compat {
        find(&tables::DECOMPOSE_COMPAT)
    } else {
        None
    };
    match found.or_else(|| find(&tables::DECOMPOSE)) {
        Some(seq) => seq.iter().copied().for_each(push),
        None => push(c),
    }
}

/// The primary composite of two characters.
pub fn compose_pair(a: u32, b: u32) -> Option<u32> {
    if (L..L + 19).contains(&a) && (V..V + V_COUNT).contains(&b) {
        return Some(S + ((a - L) * V_COUNT + b - V) * T_COUNT);
    }
    if (S..S + S_COUNT).contains(&a)
        && (a - S).is_multiple_of(T_COUNT)
        && (T + 1..T + T_COUNT).contains(&b)
    {
        return Some(a + b - T);
    }
    let i = tables::COMPOSE
        .binary_search_by_key(&(a, b), |e| (e.0, e.1))
        .ok()?;
    Some(tables::COMPOSE[i].2)
}

/// Whether `normalize` would return its input.
pub fn is_normalized(s: &[u16], form: Form) -> bool {
    let limit = form.inert_below();
    s.iter().all(|&u| u < limit) || normalize(s, form) == s
}

/// `String.prototype.normalize`.
pub fn normalize(s: &[u16], form: Form) -> Vec<u16> {
    let limit = form.inert_below();
    let plain = s.iter().position(|&u| u >= limit).unwrap_or(s.len());
    if plain == s.len() {
        return s.to_vec();
    }
    // The last inert character may still compose with what follows it.
    let start = plain.saturating_sub(1);
    let mut out = Vec::with_capacity(s.len() + 8);
    out.extend_from_slice(&s[..start]);

    let mut text: Vec<(u32, u8)> = Vec::with_capacity(s.len() - start);
    let mut run = 0;
    for c in code_points(&s[start..]) {
        decompose(c, form.compat(), |d| {
            let class = combining_class(d);
            if class == 0 {
                text[run..].sort_by_key(|e| e.1);
                text.push((d, 0));
                run = text.len();
            } else {
                text.push((d, class));
            }
        });
    }
    text[run..].sort_by_key(|e| e.1);
    if form.composes() {
        compose(&mut text);
    }
    text.iter().for_each(|&(c, _)| push_code_point(&mut out, c));
    out
}

/// Canonical composition, in place.
fn compose(text: &mut Vec<(u32, u8)>) {
    let mut starter: Option<usize> = None;
    let mut len = 0;
    for i in 0..text.len() {
        let (c, class) = text[i];
        if let Some(s) = starter {
            // Blocked if something of the same or a higher class lies between.
            let open = len == s + 1 || (text[len - 1].1 < class && text[len - 1].1 != 0);
            if open && let Some(composite) = compose_pair(text[s].0, c) {
                text[s].0 = composite;
                continue;
            }
        }
        if class == 0 {
            starter = Some(len);
        }
        text[len] = (c, class);
        len += 1;
    }
    text.truncate(len);
}
