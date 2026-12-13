//! Formatting for human summaries. IDs and continuation cursors are never wrapped.
use std::io::IsTerminal;

use unicode_general_category::{GeneralCategory, get_general_category};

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
        let mut escaped = safe_text(title).to_string();
        if let Some(width) = self.width {
            // Break only at spaces to preserve other whitespace, graphemes, and escapes.
            textwrap::fill_inplace(&mut escaped, width);
        }
        escaped
    }
}

pub(super) fn terminal_control(character: char) -> bool {
    if character.is_ascii() {
        return character.is_ascii_control();
    }
    // Joiners and non-joiners are part of written words and emoji.
    !matches!(character, '\u{200c}' | '\u{200d}')
        && matches!(
            get_general_category(character),
            GeneralCategory::Control
                | GeneralCategory::Format
                | GeneralCategory::LineSeparator
                | GeneralCategory::ParagraphSeparator
        )
}

/// Escape terminal controls and quoted-text delimiters without changing graphemes.
pub(crate) fn safe_text(value: &str) -> impl std::fmt::Display + '_ {
    std::fmt::from_fn(move |output| {
        let mut start = 0;
        for (index, character) in value.char_indices() {
            if terminal_control(character) || matches!(character, '\\' | '"') {
                output.write_str(&value[start..index])?;
                if matches!(character, '\0' | '\t' | '\n' | '\r' | '\\' | '"') {
                    write!(output, "{}", character.escape_debug())?;
                } else {
                    write!(output, "\\u{{{:x}}}", u32::from(character))?;
                }
                start = index + character.len_utf8();
            }
        }
        output.write_str(&value[start..])
    })
}

/// Describe a public attachment marker without opening the attachment.
#[cfg(feature = "cloud")]
pub(crate) fn attachment_label<'a>(
    filename: Option<&'a str>,
    file_type: Option<&'a str>,
) -> impl std::fmt::Display + 'a {
    std::fmt::from_fn(move |output| {
        output.write_str("Attachment")?;
        if let Some(filename) = filename {
            write!(output, ": {}", safe_text(filename))?;
        }
        if let Some(file_type) = file_type {
            write!(output, " ({})", safe_text(file_type))?;
        }
        output.write_str(" [bytes unavailable]")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_titles_without_losing_spaces_or_splitting_words() {
        let terminal = Terminal {
            width: Some(8),
            color: false,
        };
        let title = " Cafe\u{301}  ❤️👩‍💻 \"C:\\tmp\" \t ";
        let wrapped = terminal.title(title);
        assert!(wrapped.contains('\n'));
        assert!(wrapped.contains("❤️👩‍💻"));
        assert!(wrapped.contains(r#"\"C:\\tmp\""#));
        assert_eq!(wrapped.replace('\n', " "), safe_text(title).to_string());
        assert_eq!(terminal.title(" padded "), " padded ");
    }
}
