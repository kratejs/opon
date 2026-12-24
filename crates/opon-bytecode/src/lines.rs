//! Lines and columns of byte offsets in a source text.

/// What it takes to turn offsets into positions, also without the text.
/// Columns count UTF-16 units, as JavaScript does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lines {
    /// Offsets of all lines but the first.
    pub(crate) starts: Vec<u32>,
    /// Where characters end that take more bytes than units, in order, and how
    /// many bytes more all of them take up to there.
    pub(crate) wide: Vec<(u32, u32)>,
}

impl Lines {
    /// `text` is WTF-8.
    pub fn of(text: &[u8]) -> Lines {
        let mut lines = Lines::default();
        let mut more = 0;
        for (i, &byte) in text.iter().enumerate() {
            let next = i as u32 + 1;
            match byte {
                b'\n' => lines.starts.push(next),
                b'\r' if text.get(i + 1) != Some(&b'\n') => lines.starts.push(next),
                0xC0.. => {
                    // Bytes of the character, and those that are not a unit.
                    let (size, extra) = match byte {
                        0xF0.. => (4, 2),
                        0xE0.. => (3, 2),
                        _ => (2, 1),
                    };
                    more += extra;
                    lines.wide.push((i as u32 + size, more));
                    // U+2028 and U+2029
                    if matches!(text.get(i..i + 3), Some([0xE2, 0x80, 0xA8 | 0xA9])) {
                        lines.starts.push(i as u32 + size);
                    }
                }
                _ => {}
            }
        }
        lines
    }

    /// The line an offset is in, counted from zero.
    pub fn line(&self, offset: u32) -> usize {
        self.starts.partition_point(|&start| start <= offset)
    }
    /// Where a line starts, if there is one.
    pub fn start(&self, line: usize) -> Option<u32> {
        match line.checked_sub(1) {
            None => Some(0),
            Some(i) => self.starts.get(i).copied(),
        }
    }
    /// UTF-16 units between two offsets.
    pub fn units(&self, from: u32, to: u32) -> u32 {
        let more = |offset| {
            let i = self.wide.partition_point(|w| w.0 <= offset);
            i.checked_sub(1).map_or(0, |i| self.wide[i].1)
        };
        // An offset inside a character is no reason to overflow.
        to.saturating_sub(from)
            .saturating_sub(more(to).saturating_sub(more(from)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions() {
        let text = "aé€😀b\r\nc\rd\n\u{2028}é\u{2029}";
        let lines = Lines::of(text.as_bytes());
        // The same by looking at the text itself.
        let mut starts = vec![0];
        let ends = ['\n', '\r', '\u{2028}', '\u{2029}'];
        for (i, c) in text.char_indices() {
            let end = i + c.len_utf8();
            if ends.contains(&c) && !(c == '\r' && text[end..].starts_with('\n')) {
                starts.push(end);
            }
        }
        for (line, &start) in starts.iter().enumerate() {
            assert_eq!(lines.start(line), Some(start as u32));
        }
        assert_eq!(lines.start(starts.len()), None);
        for i in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            let line = starts.iter().rposition(|&s| s <= i).unwrap();
            assert_eq!(lines.line(i as u32), line);
            let units = text[starts[line]..i].encode_utf16().count();
            assert_eq!(lines.units(starts[line] as u32, i as u32), units as u32);
        }
    }
}
