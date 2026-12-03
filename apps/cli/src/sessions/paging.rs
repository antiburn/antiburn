//! Print copyable commands for the same search. Never use display escaping on shell arguments.

use std::{fmt::Write, path::Path};

use crate::cli::{SearchArgs, validate_search_cursor};

use super::SearchResponse;

pub(super) fn continuations(
    args: &SearchArgs,
    response: &SearchResponse,
    limit: u16,
    config_path: Option<&Path>,
    debug_terminal: bool,
) -> String {
    if args.json || (response.next_cursor.is_none() && response.previous_cursor.is_none()) {
        return String::new();
    }
    let executable = if debug_terminal {
        "antiburn-dev"
    } else {
        "antiburn"
    };
    let mut command = vec![
        executable.to_owned(),
        "search".into(),
        format!("--source={}", response.source),
        format!("--limit={limit}"),
    ];
    if let Some(path) = config_path {
        let Some(path) = path.to_str() else {
            return "Use --json for cursors. Repeat the same search with --after or --before.\n"
                .into();
        };
        command.push(format!("--config={path}"));
    }
    // --workspace selects Cloud-only mode. Combined search uses the workspace from its profile.
    if response.source == "cloud"
        && let Some(workspace) = response.workspace_id
    {
        command.push(format!("--workspace={workspace}"));
    }
    for (flag, value) in [
        ("--active-from", &args.active_from),
        ("--active-before", &args.active_before),
        ("--author-id", &args.author_id),
        ("--author-name", &args.author_name),
        ("--author-email", &args.author_email),
    ] {
        if let Some(value) = value {
            command.push(format!("{flag}={value}"));
        }
    }

    let mut text = String::new();
    for (label, flag, cursor) in [
        ("Continue with", "--after", &response.next_cursor),
        ("Previous page:", "--before", &response.previous_cursor),
    ] {
        let Some(cursor) = cursor else {
            continue;
        };
        let cursor_arg = format!("{flag}={cursor}");
        let words = command
            .iter()
            .map(String::as_str)
            .chain([cursor_arg.as_str()])
            .chain(
                args.query
                    .as_deref()
                    .into_iter()
                    .flat_map(|query| ["--", query]),
            );
        if validate_search_cursor(cursor).is_ok()
            && words.clone().all(safe_to_paste)
            && let Ok(command) = shlex::try_join(words)
        {
            let _ = writeln!(text, "{label} {command}");
        } else {
            let _ = writeln!(
                text,
                "Use --json to read this cursor. Repeat the same search with {flag}."
            );
        }
    }
    text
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
