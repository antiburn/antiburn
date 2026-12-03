//! Formatting for human summaries. IDs and continuation cursors are never wrapped.
use std::io::IsTerminal;

#[derive(Clone, Copy, Default)]
pub(crate) struct Terminal {
    width: Option<usize>,
    color: bool,
}

impl Terminal {
    pub(crate) fn stdout() -> Self {
        if !std::io::stdout().is_terminal() {
            return Self::default();
        }
        Self {
            width: terminal_size::terminal_size_of(std::io::stdout())
                .map(|(width, _)| usize::from(width.0).max(1)),
            color: std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
                && std::env::var_os("TERM").as_deref() != Some(std::ffi::OsStr::new("dumb")),
        }
    }

    pub(crate) fn label(self, label: &'static str) -> String {
        if self.color {
            format!("\x1b[36m{label}\x1b[0m")
        } else {
            label.to_owned()
        }
    }

    pub(crate) fn title(self, title: &str) -> String {
        let escaped = safe_text(title).to_string();
        match self.width {
            Some(width) => textwrap::fill(&escaped, width),
            None => escaped,
        }
    }
}

pub(super) fn terminal_control(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

/// Escape terminal controls and quoted-text delimiters without changing graphemes.
pub(crate) fn safe_text(value: &str) -> impl std::fmt::Display + '_ {
    std::fmt::from_fn(move |output| {
        let mut start = 0;
        for (index, character) in value.char_indices() {
            if terminal_control(character) || matches!(character, '\\' | '"') {
                output.write_str(&value[start..index])?;
                write!(output, "{}", character.escape_debug())?;
                start = index + character.len_utf8();
            }
        }
        output.write_str(&value[start..])
    })
}
