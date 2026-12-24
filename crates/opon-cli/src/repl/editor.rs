//! A line editor for terminals, with several lines, history and completion.
//! It is fed bytes and says when a text is finished.

use super::highlight;
use opon_std::console::{char_width, text_width};
use std::fmt::Write;

/// What a key led to.
pub enum Event {
    /// Go on.
    None,
    /// Enter was pressed; the text may be unfinished.
    Submit,
    /// Ctrl-C
    Cancel,
    /// Ctrl-D in an empty line.
    End,
    /// Tab: what stands before the cursor is to be completed.
    Complete,
}

pub struct Editor {
    text: Vec<char>,
    cursor: usize,
    history: Vec<String>,
    /// Which entry is shown; `history.len()` is the new text.
    position: usize,
    /// The new text while an entry is shown.
    draft: Vec<char>,
    /// What was cut last.
    cut: Vec<char>,
    /// Bytes of a key that has not arrived completely.
    pending: Vec<u8>,
    /// Between the marks of a paste, keys are only text.
    in_paste: bool,
    /// The text of a reverse search.
    search: Option<String>,
    /// Row of the cursor within what was drawn.
    row: usize,
    prompt: &'static str,
    colors: bool,
    pub width: usize,
}

const MORE_PROMPT: &str = "| ";

impl Editor {
    pub fn new(prompt: &'static str, colors: bool, history: Vec<String>) -> Editor {
        Editor {
            text: Vec::new(),
            cursor: 0,
            position: history.len(),
            history,
            draft: Vec::new(),
            cut: Vec::new(),
            pending: Vec::new(),
            in_paste: false,
            search: None,
            row: 0,
            prompt,
            colors,
            width: 80,
        }
    }

    pub fn text(&self) -> String {
        self.text.iter().collect()
    }
    pub fn before_cursor(&self) -> String {
        self.text[..self.cursor].iter().collect()
    }
    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// Starts a new text.
    pub fn reset(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.row = 0;
        self.position = self.history.len();
        self.search = None;
    }

    pub fn remember(&mut self, text: &str) {
        if !text.trim().is_empty() && self.history.last().is_none_or(|l| l != text) {
            self.history.push(text.to_string());
        }
        self.position = self.history.len();
    }

    pub fn insert(&mut self, text: &str) {
        for c in text.chars() {
            self.text.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    // --- Keys -------------------------------------------------------------------------

    /// Takes one key from the input. `None` if it is not complete.
    fn next_key(&mut self) -> Option<Vec<u8>> {
        let first = *self.pending.first()?;
        let length = match first {
            0x1B => {
                let second = *self.pending.get(1)?;
                match second {
                    b'[' => {
                        2 + self.pending[2..]
                            .iter()
                            .position(|b| (0x40..=0x7E).contains(b))?
                            + 1
                    }
                    b'O' => {
                        self.pending.get(2)?;
                        3
                    }
                    _ => 2,
                }
            }
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        (self.pending.len() >= length).then(|| self.pending.drain(..length).collect())
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
    }

    /// Handles the keys that have arrived, up to one that means something to
    /// the caller. `None` when there are no more.
    pub fn next_event(&mut self) -> Option<Event> {
        loop {
            let key = self.next_key()?;
            if self.in_paste {
                if key == b"\x1b[201~" {
                    self.in_paste = false;
                } else {
                    let text = String::from_utf8_lossy(&key).replace('\r', "\n");
                    self.insert(&text);
                }
                continue;
            }
            if self.search.is_some() && self.search_key(&key) {
                continue;
            }
            match self.key(&key) {
                Event::None => {}
                event => return Some(event),
            }
        }
    }

    fn key(&mut self, key: &[u8]) -> Event {
        match key {
            b"\r" | b"\n" => return Event::Submit,
            b"\t" => return Event::Complete,
            b"\x03" => return Event::Cancel,
            b"\x04" if self.text.is_empty() => return Event::End,
            b"\x04" | b"\x1b[3~" => {
                if self.cursor < self.text.len() {
                    self.text.remove(self.cursor);
                }
            }
            b"\x7f" | b"\x08" => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.text.remove(self.cursor);
                }
            }
            b"\x01" | b"\x1b[H" | b"\x1bOH" | b"\x1b[1~" => self.cursor = self.line_start(),
            b"\x05" | b"\x1b[F" | b"\x1bOF" | b"\x1b[4~" => self.cursor = self.line_end(),
            b"\x02" | b"\x1b[D" | b"\x1bOD" => self.cursor = self.cursor.saturating_sub(1),
            b"\x06" | b"\x1b[C" | b"\x1bOC" => self.cursor = (self.cursor + 1).min(self.text.len()),
            b"\x1bb" | b"\x1b[1;5D" | b"\x1b[1;3D" => self.cursor = self.word_start(),
            b"\x1bf" | b"\x1b[1;5C" | b"\x1b[1;3C" => self.cursor = self.word_end(),
            b"\x0b" => {
                let end = self.line_end();
                // At its end, joins the line with the next.
                let end = if end == self.cursor {
                    (end + 1).min(self.text.len())
                } else {
                    end
                };
                self.cut_range(self.cursor, end);
            }
            b"\x15" => self.cut_range(self.line_start(), self.cursor),
            b"\x17" | b"\x1b\x7f" | b"\x1b\x08" => self.cut_range(self.word_start(), self.cursor),
            b"\x1bd" => self.cut_range(self.cursor, self.word_end()),
            b"\x19" => {
                let text: String = self.cut.iter().collect();
                self.insert(&text);
            }
            b"\x14" => {
                if self.cursor > 0 && self.text.len() > 1 {
                    let at = self.cursor.min(self.text.len() - 1);
                    self.text.swap(at - 1, at);
                    self.cursor = at + 1;
                }
            }
            b"\x0c" => {
                print!("\x1b[H\x1b[2J");
                self.row = 0;
            }
            b"\x10" | b"\x1b[A" | b"\x1bOA" => self.up(),
            b"\x0e" | b"\x1b[B" | b"\x1bOB" => self.down(),
            b"\x12" => self.search = Some(String::new()),
            b"\x1b[200~" => self.in_paste = true,
            // Alt-Enter: a line break, whatever the text looks like.
            b"\x1b\r" | b"\x1b\n" => self.insert("\n"),
            key if key[0] >= 0x20 => {
                let text = String::from_utf8_lossy(key).into_owned();
                self.insert(&text);
            }
            _ => {}
        }
        Event::None
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor]
            .iter()
            .rposition(|&c| c == '\n')
            .map_or(0, |n| n + 1)
    }
    fn line_end(&self) -> usize {
        let rest = &self.text[self.cursor..];
        rest.iter()
            .position(|&c| c == '\n')
            .map_or(self.text.len(), |n| self.cursor + n)
    }
    fn word_start(&self) -> usize {
        let is_word = |i: usize| self.text[i].is_alphanumeric() || self.text[i] == '_';
        let mut at = self.cursor;
        while at > 0 && !is_word(at - 1) {
            at -= 1;
        }
        while at > 0 && is_word(at - 1) {
            at -= 1;
        }
        at
    }
    fn word_end(&self) -> usize {
        let is_word = |i: usize| self.text[i].is_alphanumeric() || self.text[i] == '_';
        let mut at = self.cursor;
        while at < self.text.len() && !is_word(at) {
            at += 1;
        }
        while at < self.text.len() && is_word(at) {
            at += 1;
        }
        at
    }
    fn cut_range(&mut self, start: usize, end: usize) {
        if start < end {
            self.cut = self.text.drain(start..end).collect();
            self.cursor = start;
        }
    }

    /// To the line above, or in the first line to the entry before.
    fn up(&mut self) {
        let start = self.line_start();
        if start > 0 {
            let column = self.cursor - start;
            self.cursor = start - 1;
            let above = self.line_start();
            self.cursor = (above + column).min(self.cursor);
        } else if self.position > 0 {
            self.show(self.position - 1);
        }
    }
    fn down(&mut self) {
        let end = self.line_end();
        if end < self.text.len() {
            let column = self.cursor - self.line_start();
            self.cursor = end + 1;
            self.cursor = (self.cursor + column).min(self.line_end());
        } else if self.position < self.history.len() {
            self.show(self.position + 1);
        }
    }
    fn show(&mut self, position: usize) {
        if self.position == self.history.len() {
            self.draft = std::mem::take(&mut self.text);
        }
        self.position = position;
        self.text = match self.history.get(position) {
            Some(entry) => entry.chars().collect(),
            None => std::mem::take(&mut self.draft),
        };
        self.cursor = self.text.len();
    }

    // --- Search -----------------------------------------------------------------------

    /// Returns false for a key that ends the search and means something else.
    fn search_key(&mut self, key: &[u8]) -> bool {
        let Some(search) = &mut self.search else {
            return false;
        };
        let mut from = self.position;
        match key {
            b"\x12" => {}
            b"\x7f" | b"\x08" => {
                search.pop();
                from = self.history.len();
            }
            b"\x07" | b"\x03" => {
                self.search = None;
                self.show(self.history.len());
                return true;
            }
            key if key[0] >= 0x20 && key[0] != 0x1B => {
                search.push_str(&String::from_utf8_lossy(key));
                from = (from + 1).min(self.history.len());
            }
            _ => {
                self.search = None;
                return false;
            }
        }
        let search = search.clone();
        if !search.is_empty()
            && let Some(found) = self.history[..from]
                .iter()
                .rposition(|h| h.contains(&search))
        {
            self.show(found);
        }
        true
    }

    // --- Drawing ----------------------------------------------------------------------

    /// Draws the text again, over what was drawn before.
    pub fn draw(&mut self) -> String {
        let mut out = self.erase();
        let styles = if self.colors {
            highlight::styles(&self.text)
        } else {
            vec![""; self.text.len()]
        };
        let partner = highlight::matching_bracket(&self.text, self.cursor).filter(|_| self.colors);
        let (mut row, mut column) = (0, 0);
        let mut place = (0, 0);
        let prompt = match &self.search {
            Some(search) => format!("(reverse-i-search)`{search}': "),
            None => self.prompt.to_string(),
        };
        out.push_str(&prompt);
        column += text_width(&prompt);
        let mut style = "";
        // One more than there are characters: the cursor may be behind them.
        #[allow(clippy::needless_range_loop)]
        for i in 0..=self.text.len() {
            if i == self.cursor {
                place = (row, column);
            }
            let Some(&c) = self.text.get(i) else { break };
            if styles[i] != style {
                style = styles[i];
                let _ = write!(out, "\x1b[{}m", if style.is_empty() { "0" } else { style });
            }
            if c == '\n' {
                let _ = write!(out, "\x1b[0m\r\n{MORE_PROMPT}");
                style = "";
                row += 1;
                column = MORE_PROMPT.len();
                continue;
            }
            // Control characters, from a paste, would move the cursor.
            let shown = if c == '\t' {
                ' '
            } else if c.is_control() {
                '?'
            } else {
                c
            };
            let width = char_width(shown);
            if column + width > self.width {
                out.push_str("\r\n");
                row += 1;
                column = 0;
                if i == self.cursor {
                    place = (row, column);
                }
            }
            if partner == Some(i) {
                let _ = write!(out, "\x1b[1;4m{shown}\x1b[0m");
                style = "";
            } else {
                out.push(shown);
            }
            column += width;
        }
        out.push_str("\x1b[0m");
        if column >= self.width {
            // The terminal has not begun the next row yet.
            out.push_str("\r\n");
            if place == (row, column) {
                place = (row + 1, 0);
            }
            row += 1;
        }
        if row > place.0 {
            let _ = write!(out, "\x1b[{}A", row - place.0);
        }
        out.push('\r');
        if place.1 > 0 {
            let _ = write!(out, "\x1b[{}C", place.1);
        }
        self.row = place.0;
        out
    }

    /// Takes away what was drawn.
    pub fn erase(&self) -> String {
        let up = if self.row > 0 {
            format!("\x1b[{}A", self.row)
        } else {
            String::new()
        };
        up + "\r\x1b[J"
    }
    /// The cursor is at the start of a free line now.
    pub fn forget_place(&mut self) {
        self.row = 0;
    }

    /// Puts the cursor behind the text, before something else is printed.
    pub fn leave(&mut self) -> String {
        self.cursor = self.text.len();
        self.search = None;
        let out = self.draw();
        self.row = 0;
        out + "\r\n"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(keys: &str) -> (Editor, usize) {
        let mut editor = Editor::new("> ", false, vec!["one".into(), "two".into()]);
        editor.feed(keys.as_bytes());
        let events = std::iter::from_fn(|| editor.next_event()).count();
        (editor, events)
    }
    #[track_caller]
    fn check(keys: &str, text: &str, cursor: usize) {
        let (editor, _) = typed(keys);
        assert_eq!((&*editor.text(), editor.cursor), (text, cursor));
    }

    #[test]
    fn edits() {
        check("abc\x1b[D\x7fX", "aXc", 2);
        check("ab cd\x17", "ab ", 3);
        check("ab cd\x17\x19\x19", "ab cdcd", 7);
        check("abc\x01\x0b\x19!", "abc!", 4);
        check("äö\x1b[D\x7f", "ö", 0);
        check("ab\x14", "ba", 2);
        check("\x1b[200~a\rb\x1b[201~c", "a\nbc", 4);
    }

    #[test]
    fn moves_through_lines_and_history() {
        check("new\x1b[A", "two", 3);
        check("new\x1b[A\x1b[A\x1b[B\x1b[B", "new", 3);
        check("ab\x1b\rcde\x1b[A", "ab\ncde", 2);
        check("\x12on", "one", 3);
        check("x\x12zz\x07", "x", 1);
    }

    #[test]
    fn keys_may_arrive_in_parts() {
        let mut editor = Editor::new("> ", false, vec![]);
        editor.feed(b"ab\x1b[");
        assert!(editor.next_event().is_none());
        editor.feed(b"D\xC3");
        assert!(editor.next_event().is_none());
        editor.feed(b"\xA4\r");
        assert!(matches!(editor.next_event(), Some(Event::Submit)));
        assert_eq!(editor.text(), "aäb");
    }

    #[test]
    fn draws_wrapped_text() {
        let mut editor = Editor::new("> ", false, vec![]);
        editor.width = 6;
        editor.insert("abcdef");
        // Four fit behind the prompt; the cursor is in the second row.
        assert_eq!(editor.draw(), "\r\x1b[J> abcd\r\nef\x1b[0m\r\x1b[2C");
        assert_eq!(editor.row, 1);
    }
}
