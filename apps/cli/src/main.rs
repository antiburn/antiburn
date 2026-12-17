use std::process::ExitCode;

use clap::{CommandFactory, FromArgMatches};
use tokio::io::AsyncWriteExt;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut command = antiburn_cli::cli::Cli::command();
    if std::env::args_os().next().is_some_and(|arg| {
        std::path::Path::new(&arg).file_stem() == Some(std::ffi::OsStr::new("antiburn-dev"))
    }) {
        command = command.bin_name("antiburn-dev");
    }
    let mut matches = match command.try_get_matches() {
        Ok(matches) => matches,
        Err(error)
            if error.use_stderr()
                && std::env::args_os()
                    .take_while(|arg| arg != "--")
                    .any(|arg| arg == "--json") =>
        {
            report_error(&error.to_string(), true, 2).await;
            return ExitCode::from(2);
        }
        Err(error) => error.exit(),
    };
    let json = matches
        .subcommand()
        .is_some_and(|(_, args)| args.try_get_one::<bool>("json").ok().flatten() == Some(&true));
    let cli = antiburn_cli::cli::Cli::from_arg_matches_mut(&mut matches)
        .unwrap_or_else(|error| error.exit());
    let response = match antiburn_cli::run_with_tracing(cli).await {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(event = "cli_command_failed", error = %error);
            report_error(&error.to_string(), json, error.exit_code()).await;
            return ExitCode::from(error.exit_code());
        }
    };

    if let Err(error) = response.write_stdout().await {
        tracing::error!(event = "cli_delivery_failed", error = %error);
        report_error(&error, json, 1).await;
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Read commands use fixed code prefixes. Keep arbitrary error text out of the code field.
fn json_error(message: &str, exit_code: u8) -> String {
    let default = if exit_code == 2 {
        "invalid_query"
    } else {
        "read_failed"
    };
    let (code, message) = message
        .split_once(": ")
        .filter(|(code, _)| {
            matches!(
                *code,
                "access_denied"
                    | "approval_required"
                    | "author_ambiguous"
                    | "author_lookup_limit"
                    | "author_not_found"
                    | "catalog_unavailable"
                    | "costs_unavailable"
                    | "evidence_unavailable"
                    | "forbidden"
                    | "index_busy"
                    | "invalid_continuation"
                    | "invalid_query"
                    | "message_view_unavailable"
                    | "not_connected"
                    | "not_found"
                    | "output_limit"
                    | "reauth_required"
                    | "revision_changed"
                    | "service_unavailable"
                    | "session_query_unavailable"
                    | "source_changed"
                    | "summary_unavailable"
                    | "temporarily_unavailable"
                    | "timeout"
                    | "too_many_buckets"
                    | "too_many_sessions"
                    | "unauthenticated"
            )
        })
        .unwrap_or((default, message));
    let retryable = matches!(
        code,
        "catalog_unavailable"
            | "service_unavailable"
            | "temporarily_unavailable"
            | "timeout"
            | "index_busy"
    );
    serde_json::json!({"error":{"code":code,"message":message.trim_end(),"retryable":retryable}})
        .to_string()
}

async fn report_error(message: &str, json: bool, exit_code: u8) {
    let message = if json {
        json_error(message, exit_code)
    } else {
        format!("antiburn: {message}")
    };
    let mut stderr = tokio::io::stderr();
    let _ = stderr.write_all(message.as_bytes()).await;
    let _ = stderr.write_all(b"\n").await;
    let _ = stderr.flush().await;
}
