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

    pub(crate) fn title(self, escaped: String) -> String {
        match self.width {
            Some(width) => textwrap::fill(&escaped, width),
            None => escaped,
        }
    }
}
