//! Render only the terminal behavior used by Claude's startup display.

use std::collections::VecDeque;

pub(super) const MAX_SCREEN_CELLS: usize = 16 * 1024;
const MAX_PENDING_BYTES: usize = 4 * 1024;

/// Replace malformed UTF-8 and return the end of the valid text. Keep a
/// partial character at the end so the next read can complete it.
fn replace_invalid_utf8(bytes: &mut Vec<u8>) -> usize {
    let tail = bytes
        .utf8_chunks()
        .last()
        .expect("malformed UTF-8 has at least one chunk")
        .invalid();
    let incomplete = std::str::from_utf8(tail).is_err_and(|error| error.error_len().is_none());
    let end = bytes.len() - if incomplete { tail.len() } else { 0 };
    let mut decoded = String::from_utf8_lossy(&bytes[..end])
        .into_owned()
        .into_bytes();
    let valid_end = decoded.len();
    decoded.extend_from_slice(&bytes[end..]);
    *bytes = decoded;
    valid_end
}

/// The type of control string that the screen skips. ST is ESC followed by `\`.
enum IgnoredControlString {
    Osc,
    StOnly,
}

impl IgnoredControlString {
    /// Return the text after the terminator. An escape other than ST interrupts
    /// the string and stays in the input. Return `None` if the string needs more bytes.
    fn consume<'a>(&self, input: &'a str) -> Option<&'a str> {
        let end = match self {
            Self::Osc => input.find(['\x07', '\x1b']),
            Self::StOnly => input.find('\x1b'),
        }?;
        let rest = &input[end..];
        if rest == "\x1b" {
            return None;
        }
        Some(
            rest.strip_prefix('\x07')
                .or_else(|| rest.strip_prefix("\x1b\\"))
                .unwrap_or(rest),
        )
    }
}

/// The visible rows of Claude's startup screen. Track basic cursor movement,
/// wrapping, and erase commands. Treat each Unicode character as one cell.
pub(super) struct StartupScreen {
    cells: VecDeque<char>,
    cols: usize,
    row: usize,
    // A column one past the right edge delays wrapping until the next character.
    col: usize,
    in_synchronized_redraw: bool,
    changed: bool,
    ignored_string: Option<IgnoredControlString>,
    pending: Vec<u8>,
}

impl StartupScreen {
    pub(super) fn new(rows: u16, cols: u16) -> Option<Self> {
        let (rows, cols) = (usize::from(rows), usize::from(cols));
        if rows == 0 || cols == 0 || rows * cols > MAX_SCREEN_CELLS {
            return None;
        }
        Some(Self {
            cells: VecDeque::from(vec![' '; rows * cols]),
            cols,
            row: 0,
            col: 0,
            in_synchronized_redraw: false,
            changed: false,
            ignored_string: None,
            pending: Vec::new(),
        })
    }

    /// Apply new PTY bytes. Keep an unfinished character or escape for the
    /// next read. Discard control string payloads as they arrive. Return
    /// false when the unfinished input exceeds the buffer limit.
    pub(super) fn process(&mut self, input: &[u8]) -> bool {
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(input);
        let available = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(error) => {
                let valid_end = if error.error_len().is_none() {
                    error.valid_up_to()
                } else {
                    replace_invalid_utf8(&mut bytes)
                };
                std::str::from_utf8(&bytes[..valid_end]).expect("valid UTF-8 prefix")
            }
        };
        let consumed = available.len() - self.draw(available).len();
        bytes.drain(..consumed);
        if bytes.len() > MAX_PENDING_BYTES {
            return false;
        }
        self.pending = bytes;
        true
    }

    fn draw<'a>(&mut self, mut remaining: &'a str) -> &'a str {
        loop {
            if let Some(string) = &self.ignored_string {
                let Some(rest) = string.consume(remaining) else {
                    return if remaining.ends_with('\x1b') {
                        &remaining[remaining.len() - 1..]
                    } else {
                        ""
                    };
                };
                self.ignored_string = None;
                remaining = rest;
            }
            let Some(ch) = remaining.chars().next() else {
                return remaining;
            };
            let rest = &remaining[ch.len_utf8()..];
            match ch {
                '\x1b' => {
                    let Some(rest) = self.consume_escape(rest) else {
                        return remaining;
                    };
                    remaining = rest;
                    continue;
                }
                '\r' => self.col = 0,
                '\n' => self.line_feed(),
                ch if !ch.is_control() => self.print(ch),
                _ => {}
            }
            remaining = rest;
        }
    }

    fn line_feed(&mut self) {
        self.col = self.col.min(self.cols - 1);
        if self.row + 1 < self.cells.len() / self.cols {
            self.row += 1;
        } else {
            self.cells.rotate_left(self.cols);
            for cell in self.cells.range_mut(self.row * self.cols..) {
                *cell = ' ';
            }
            self.changed = true;
        }
    }

    fn print(&mut self, ch: char) {
        if self.col == self.cols {
            self.col = 0;
            self.line_feed();
        }
        let cell = &mut self.cells[self.row * self.cols + self.col];
        self.changed |= *cell != ch;
        *cell = ch;
        self.col += 1;
    }

    /// Consume an escape or start an ignored control string. Return `None`
    /// if the escape needs more bytes.
    fn consume_escape<'a>(&mut self, input: &'a str) -> Option<&'a str> {
        let introducer = *input.as_bytes().first()?;
        let ignored_string = match introducer {
            b']' => Some(IgnoredControlString::Osc),
            b'P' | b'X' | b'^' | b'_' => Some(IgnoredControlString::StOnly),
            _ => None,
        };
        if ignored_string.is_some() {
            self.ignored_string = ignored_string;
            return Some(&input[1..]);
        }

        let csi = input.strip_prefix('[');
        let (sequence, final_start) = csi.map_or((input, 0x30), |csi| (csi, 0x40));
        let end = sequence
            .bytes()
            .take_while(|byte| (0x20..final_start).contains(byte))
            .count();
        let command = *sequence.as_bytes().get(end)?;
        if !(final_start..=0x7e).contains(&command) {
            // Leave the unexpected byte for the next draw step. It can
            // start another escape sequence.
            return Some(&sequence[end..]);
        }
        if csi.is_some() {
            self.apply_csi(&sequence[..end], command);
        }
        Some(&sequence[end + 1..])
    }

    fn apply_csi(&mut self, parameters: &str, command: u8) {
        if parameters == "?2026" {
            match command {
                b'h' => self.in_synchronized_redraw = true,
                b'l' => self.in_synchronized_redraw = false,
                _ => {}
            }
            return;
        }

        let number = |field: &str| {
            field.chars().try_fold(0usize, |value, ch| {
                let digit = ch.to_digit(10)? as usize;
                Some(value.saturating_mul(10).saturating_add(digit))
            })
        };
        let (first, second) = parameters.split_once(';').unwrap_or((parameters, ""));
        let (Some(first), Some(second)) = (number(first), number(second)) else {
            return;
        };
        let step = first.max(1);
        let col = self.col.min(self.cols - 1);
        let (row, col) = match command {
            b'A' => (self.row.saturating_sub(step), col),
            b'B' => (self.row.saturating_add(step), col),
            b'C' => (self.row, col.saturating_add(step)),
            b'D' => (self.row, col.saturating_sub(step)),
            b'E' => (self.row.saturating_add(step), 0),
            b'F' => (self.row.saturating_sub(step), 0),
            b'G' => (self.row, step - 1),
            b'H' | b'f' => (step - 1, second.saturating_sub(1)),
            b'd' => (step - 1, col),
            b'J' | b'K' => {
                self.erase(command, first);
                return;
            }
            _ => return,
        };
        self.row = row.min(self.cells.len() / self.cols - 1);
        self.col = col.min(self.cols - 1);
    }

    fn erase(&mut self, command: u8, mode: usize) {
        let start = self.row * self.cols;
        let cursor = start + self.col.min(self.cols - 1);
        let end = start + self.cols;
        let range = match (command, mode) {
            (b'J', 0) => cursor..self.cells.len(),
            (b'J', 1) => 0..cursor + 1,
            (b'J', 2) => 0..self.cells.len(),
            (b'K', 0) => cursor..end,
            (b'K', 1) => start..cursor + 1,
            (b'K', 2) => start..end,
            _ => return,
        };
        for cell in self.cells.range_mut(range) {
            self.changed |= *cell != ' ';
            *cell = ' ';
        }
    }

    /// Return updated rows only after the current redraw is complete.
    pub(super) fn take_changed_contents(&mut self) -> Option<String> {
        if !self.changed
            || !self.pending.is_empty()
            || self.ignored_string.is_some()
            || self.in_synchronized_redraw
        {
            return None;
        }
        self.changed = false;
        let mut output = String::new();
        for row in self.cells.make_contiguous().chunks_exact(self.cols) {
            if let Some(last) = row.iter().rposition(|&ch| ch != ' ') {
                output.extend(&row[..=last]);
            }
            output.push('\n');
        }
        output.truncate(output.trim_end_matches('\n').len());
        Some(output)
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_PENDING_BYTES, StartupScreen};

    #[test]
    fn osc_and_sgr_do_not_write_visible_cells() {
        let output = "\x1b]0;hidden\x07\x1b]2;hidden\x1b\\\x1b[32m❯ Yes\x1b[0m";
        let mut screen = StartupScreen::new(2, 12).unwrap();
        for byte in output.as_bytes() {
            assert!(screen.process(&[*byte]));
        }
        assert_eq!(screen.take_changed_contents().as_deref(), Some("❯ Yes"));
    }

    #[test]
    fn skips_long_split_control_strings() {
        let chunk = vec![b'x'; MAX_PENDING_BYTES / 2];
        for introducer in ["]0;", "P", "X", "^", "_"] {
            let mut screen = StartupScreen::new(2, 12).unwrap();
            assert!(screen.process(format!("❯ \x1b{introducer}").as_bytes()));
            for _ in 0..3 {
                assert!(screen.process(&chunk), "{introducer:?}");
            }
            assert_eq!(screen.take_changed_contents(), None);
            assert!(screen.process(b"\x1b"));
            assert_eq!(screen.take_changed_contents(), None);
            assert!(screen.process(b"\\Yes"));
            assert_eq!(screen.take_changed_contents().as_deref(), Some("❯ Yes"));
        }
    }

    #[test]
    fn split_escape_ends_control_string_and_starts_csi() {
        for control_string in [
            "\x1b]0;hidden",
            "\x1bP\x07hidden",
            "\x1bX\x07hidden",
            "\x1b^\x07hidden",
            "\x1b_\x07hidden",
        ] {
            let mut screen = StartupScreen::new(2, 12).unwrap();
            assert!(screen.process(b"old"));
            assert!(screen.process(control_string.as_bytes()));
            assert_eq!(screen.take_changed_contents(), None, "{control_string:?}");
            assert!(screen.process(b"\x1b"));
            assert_eq!(screen.take_changed_contents(), None);
            assert!(screen.process(b"[Hprompt"));
            assert_eq!(
                screen.take_changed_contents().as_deref(),
                Some("prompt"),
                "{control_string:?}",
            );
        }
    }

    #[test]
    fn an_unrecognized_escape_does_not_hide_later_output() {
        let mut screen = StartupScreen::new(2, 12).unwrap();
        assert!(screen.process(b"\x1b\x1b[Hprompt"));
        assert_eq!(screen.take_changed_contents().as_deref(), Some("prompt"));
    }

    #[test]
    fn wrap_scrolls_and_line_erase_uses_the_current_column() {
        let output = b"abcdefghijk\x1b[2G\x1b[K";
        let mut screen = StartupScreen::new(2, 4).unwrap();
        assert!(screen.process(output));
        assert_eq!(screen.take_changed_contents().as_deref(), Some("efgh\ni"));
    }

    #[test]
    fn waits_for_the_end_of_a_synchronized_redraw() {
        let mut screen = StartupScreen::new(2, 8).unwrap();
        assert!(screen.process(b"old\r\x1b[?2026hnew"));
        assert_eq!(screen.take_changed_contents(), None);
        assert!(screen.process(b"\x1b[?2026l"));
        assert_eq!(screen.take_changed_contents().as_deref(), Some("new"));
    }

    #[test]
    fn preserves_rows_until_the_cli_replaces_them() {
        let mut screen = StartupScreen::new(2, 12).unwrap();
        assert!(screen.process(b"Workspace\r\nNo"));
        assert_eq!(
            screen.take_changed_contents().as_deref(),
            Some("Workspace\nNo")
        );
        let styles = b"\x1b[0m".repeat(1024);
        for _ in 0..5 {
            assert!(screen.process(&styles));
        }
        assert_eq!(screen.take_changed_contents(), None);
        assert!(screen.process(b"\rYes"));
        assert_eq!(
            screen.take_changed_contents().as_deref(),
            Some("Workspace\nYes")
        );
    }
}
