//! Print copyable commands for the same search. Never use display escaping on shell arguments.

use std::{fmt::Write, path::PathBuf};

use crate::cli::{SearchArgs, validate_search_cursor};

use super::SearchResponse;

/// Keep the search options and profile needed to reproduce a page request.
pub(super) struct Context {
    pub args: SearchArgs,
    pub limit: u16,
    pub config_path: Option<PathBuf>,
    pub debug_terminal: bool,
}

impl Context {
    /// Write a command or a manual hint for each available cursor.
    pub(super) fn write(&self, text: &mut String, response: &SearchResponse) {
        let command = self.command_words(response);
        for (label, flag, cursor) in [
            ("Continue with", "--after", &response.next_cursor),
            ("Previous page:", "--before", &response.previous_cursor),
        ] {
            let Some(cursor) = cursor else {
                continue;
            };
            let hint = command.as_ref().and_then(|command| {
                validate_search_cursor(cursor).ok()?;
                let cursor_arg = format!("{flag}={cursor}");
                let words = command
                    .iter()
                    .map(String::as_str)
                    .chain([cursor_arg.as_str()])
                    .chain(
                        self.args
                            .query
                            .as_deref()
                            .into_iter()
                            .flat_map(|query| ["--", query]),
                    );
                if !words.clone().all(safe_to_paste) {
                    return None;
                }
                shlex::try_join(words).ok()
            });
            if let Some(command) = hint {
                let _ = writeln!(text, "{label} {command}");
            } else {
                let _ = writeln!(
                    text,
                    "Use --json to read this cursor. Repeat the same search with {flag}."
                );
            }
        }
    }

    fn command_words(&self, response: &SearchResponse) -> Option<Vec<String>> {
        let executable = if self.debug_terminal {
            "antiburn-dev"
        } else {
            "antiburn"
        };
        let mut command = vec![
            executable.to_owned(),
            "search".into(),
            format!("--source={}", response.source),
            format!("--limit={}", self.limit),
        ];
        if let Some(path) = &self.config_path {
            // Dropping an explicit path could make the command use another profile.
            command.push(format!("--config={}", path.to_str()?));
        }
        // --workspace selects Cloud-only mode. Combined search uses the workspace from its profile.
        if response.source == "cloud"
            && let Some(workspace) = response.workspace_id
        {
            command.push(format!("--workspace={workspace}"));
        }
        let filters = &self.args.filters;
        for (field, value) in filters.selectors().into_iter().chain([
            ("author_id", filters.author_id.as_deref()),
            ("author_name", filters.author_name.as_deref()),
            ("author_email", filters.author_email.as_deref()),
            ("sort", self.args.page.sort.as_deref()),
        ]) {
            if let Some(value) = value {
                let flag = match field {
                    "repository" => "--repo".into(),
                    "pull_request" => "--pr".into(),
                    _ => format!("--{}", field.replace('_', "-")),
                };
                command.push(format!("{flag}={value}"));
            }
        }
        if let Some(id) = filters.parent_session_id {
            command.push(format!("--parent-session-id={id}"));
        }
        if filters.summary {
            command.push("--summary".into());
        }
        Some(command)
    }
}

/// Quoting protects shell syntax. Keep control codes and text direction out of pasted commands.
fn safe_to_paste(word: &str) -> bool {
    !word.chars().any(|character| {
        character.is_control()
            || matches!(
                character,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    use clap::Parser;

    use crate::cli::{Cli, Command};

    use super::super::{SearchResponse, SearchSources, SessionOutput, SourceState};

    #[tokio::test]
    async fn non_utf8_config_path_keeps_both_manual_paging_hints() {
        let path = OsStr::from_bytes(b"synthetic-cli-\xff.json");
        let cli = Cli::try_parse_from([
            OsStr::new("antiburn"),
            OsStr::new("--config"),
            path,
            OsStr::new("search"),
        ])
        .unwrap();
        let Command::Search(args) = cli.command else {
            panic!("expected search arguments");
        };
        let response = SearchResponse {
            source: "cloud",
            sources: SearchSources {
                local: None,
                cloud: Some(SourceState { truncated: true }),
            },
            workspace_id: Some(uuid::Uuid::from_u128(1)),
            sessions: Vec::new(),
            truncated: true,
            next_cursor: Some("synthetic-next".into()),
            previous_cursor: Some("synthetic-previous".into()),
            rank_version: Some(1),
            author_filter_applied: None,
            schema_version: None,
            page: None,
            index_incomplete: None,
            catalog_coverage: None,
            event_coverage: None,
            summary: None,
        };

        let mut output = Vec::new();
        SessionOutput::from_search(args, response, 7, cli.config, false)
            .write(&mut output, crate::terminal::Terminal::default())
            .await
            .unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            concat!(
                "0 sessions (cloud)\n",
                "More matches may exist. Narrow the query or raise --limit.\n",
                "Use --json to read this cursor. Repeat the same search with --after.\n",
                "Use --json to read this cursor. Repeat the same search with --before.\n",
            )
        );
    }
}
