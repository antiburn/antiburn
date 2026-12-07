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
    let cli = antiburn_cli::cli::Cli::from_arg_matches_mut(&mut command.get_matches())
        .unwrap_or_else(|error| error.exit());
    let response = match antiburn_cli::run_with_tracing(cli).await {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(event = "cli_command_failed", error = %error);
            report_error(&format!("antiburn: {error}")).await;
            return ExitCode::from(error.exit_code());
        }
    };

    if let Err(error) = response.write_stdout().await {
        tracing::error!(event = "cli_delivery_failed", error = %error);
        report_error(&format!("antiburn: {error}")).await;
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn report_error(message: &str) {
    let mut stderr = tokio::io::stderr();
    let _ = stderr.write_all(message.as_bytes()).await;
    let _ = stderr.write_all(b"\n").await;
    let _ = stderr.flush().await;
}
