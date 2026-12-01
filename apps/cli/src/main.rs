use std::process::ExitCode;

use clap::Parser;
use tokio::io::AsyncWriteExt;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = antiburn_cli::cli::Cli::parse();
    // The debug terminal link must never fall back to the release profile.
    if cli.config.is_none()
        && !matches!(cli.command, antiburn_cli::cli::Command::Capabilities { .. })
        && std::env::args_os().next().is_some_and(|name| {
            std::path::Path::new(&name)
                .file_name()
                .is_some_and(|name| name == "antiburn-dev")
        })
    {
        report_error("antiburn-dev: pass --config PATH for your debug profile.").await;
        return ExitCode::from(2);
    }
    let response = match antiburn_cli::run_with_tracing(cli).await {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(event = "cli_command_failed", error = %error);
            report_error(&format!("antiburn: {error}")).await;
            return ExitCode::from(error.exit_code());
        }
    };

    if let Err(error) = response.write(&mut tokio::io::stdout()).await {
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
