pub mod checks;
pub mod cli;
#[cfg(feature = "cloud")]
mod cloud;
mod compact;
mod config;
mod delivery;
mod document;
mod logging;
pub mod search;
mod sessions;
mod terminal;

use crate::cli::Command;

#[derive(Debug)]
pub struct CliError {
    message: String,
    exit_code: u8,
}

impl CliError {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit_code: 2,
        }
    }

    fn runtime(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit_code: 1,
        }
    }

    pub const fn exit_code(&self) -> u8 {
        self.exit_code
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

#[derive(Debug, serde::Serialize)]
pub struct Capabilities {
    pub version: &'static str,
    pub delivery_protocols: [&'static str; 1],
}

pub enum Response {
    Capabilities(Capabilities),
    Checks(checks::PendingChecks),
    Delivery(delivery::DeliveryResponse),
    Sessions(sessions::SessionOutput),
    #[cfg(feature = "cloud")]
    CloudOutput(String),
}

impl Response {
    /// Write the command response. Checks and capabilities always use JSON.
    pub async fn write<W: tokio::io::AsyncWrite + Unpin>(
        self,
        writer: &mut W,
    ) -> Result<(), String> {
        self.write_summary(writer, terminal::Terminal::default())
            .await
    }

    pub async fn write_stdout(self) -> Result<(), String> {
        self.write_summary(&mut tokio::io::stdout(), terminal::Terminal::stdout())
            .await
    }

    async fn write_summary<W: tokio::io::AsyncWrite + Unpin>(
        self,
        writer: &mut W,
        terminal: terminal::Terminal,
    ) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;

        match self {
            Self::Checks(pending) => pending.write_json(writer).await,
            Self::Capabilities(response) => write_response(writer, &response).await,
            Self::Delivery(response) => {
                let mut output = serde_json::to_vec(&response)
                    .map_err(|error| format!("could not serialize delivery response: {error}"))?;
                output.push(b'\n');
                writer
                    .write_all(&output)
                    .await
                    .map_err(|error| format!("could not write delivery response: {error}"))?;
                writer
                    .flush()
                    .await
                    .map_err(|error| format!("could not flush delivery response: {error}"))
            }
            #[cfg(feature = "cloud")]
            Self::CloudOutput(text) => write_output(writer, text.as_bytes()).await,
            Self::Sessions(response) => response.write(writer, terminal).await,
        }
    }
}

async fn write_response(
    writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    response: &impl serde::Serialize,
) -> Result<(), String> {
    let mut output = serde_json::to_vec(response).map_err(|error| error.to_string())?;
    output.push(b'\n');
    write_output(writer, &output).await
}

async fn write_output(
    writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    output: &[u8],
) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;

    writer
        .write_all(output)
        .await
        .map_err(|error| error.to_string())?;
    writer.flush().await.map_err(|error| error.to_string())
}

pub async fn run(cli: cli::Cli) -> Result<Response, CliError> {
    run_command(cli, false, false).await
}

pub async fn run_with_tracing(cli: cli::Cli) -> Result<Response, CliError> {
    let debug_terminal = std::env::args_os().next().is_some_and(|name| {
        std::path::Path::new(&name)
            .file_name()
            .is_some_and(|name| name == "antiburn-dev")
    });
    run_command(cli, true, debug_terminal).await
}

async fn run_command(
    cli: cli::Cli,
    tracing: bool,
    debug_terminal: bool,
) -> Result<Response, CliError> {
    let cli::Cli { config, command } = cli;
    let (session_id, delivery_v1, consumer, ack) = match command {
        Command::Capabilities { .. } => {
            return Ok(Response::Capabilities(Capabilities {
                version: env!("CARGO_PKG_VERSION"),
                delivery_protocols: ["delivery-v1"],
            }));
        }
        Command::Search(args) => {
            let profile = load_config(config.as_deref(), debug_terminal).await?;
            let limit = args.limit.unwrap_or(profile.search_limit);
            let response = sessions::search(&args, limit, profile).await?;
            return Ok(Response::Sessions(sessions::SessionOutput::from_search(
                args,
                response,
                #[cfg(feature = "cloud")]
                limit,
                #[cfg(feature = "cloud")]
                config,
                #[cfg(feature = "cloud")]
                debug_terminal,
            )));
        }
        #[cfg(feature = "cloud")]
        Command::Workspaces(args) => {
            let config = load_config(config.as_deref(), debug_terminal).await?;
            return cloud::workspaces::list(args, &config)
                .await
                .map(Response::CloudOutput)
                .map_err(CliError::runtime);
        }
        #[cfg(feature = "cloud")]
        Command::Members(args) => {
            let config = load_config(config.as_deref(), debug_terminal).await?;
            return cloud::members::list(args, &config)
                .await
                .map(Response::CloudOutput)
                .map_err(CliError::runtime);
        }
        #[cfg(feature = "cloud")]
        Command::List(args) => {
            let config = load_config(config.as_deref(), debug_terminal).await?;
            return cloud::query::list(args, &config)
                .await
                .map(Response::CloudOutput)
                .map_err(CliError::runtime);
        }
        #[cfg(feature = "cloud")]
        Command::Costs(args) => {
            if matches!((&args.from, &args.until), (Some(from), Some(until)) if from >= until) {
                return Err(CliError::usage("--from must be before --until"));
            }
            let config = load_config(config.as_deref(), debug_terminal).await?;
            return cloud::costs::get(args, &config)
                .await
                .map(Response::CloudOutput)
                .map_err(CliError::runtime);
        }
        Command::Get(args) => {
            #[cfg(feature = "cloud")]
            if args.output.compact && args.message_view == Some(cli::MessageView::Original) {
                return Err(CliError::usage(
                    "use --json without --compact for --message-view original",
                ));
            }
            #[cfg(feature = "cloud")]
            if matches!(args.source, cli::GetSource::Local) {
                if args.workspace.is_some() {
                    return Err(CliError::usage("--workspace requires --source cloud"));
                }
                if args.matched_revision.is_some() {
                    return Err(CliError::usage(
                        "--matched-revision requires --source cloud",
                    ));
                }
                if args.message_view.is_some() {
                    return Err(CliError::usage("--message-view requires --source cloud"));
                }
                if args.evidence.is_evidence() || args.evidence.full {
                    return Err(CliError::usage(
                        "document view options require --source cloud",
                    ));
                }
            }
            validate_id(&args.session_id).map_err(CliError::usage)?;
            let profile = load_config(config.as_deref(), debug_terminal).await?;
            #[cfg(feature = "cloud")]
            if args.evidence.is_evidence() {
                return cloud::evidence::get(args, &profile)
                    .await
                    .map(Response::CloudOutput)
                    .map_err(CliError::runtime);
            }
            return sessions::get(args, profile)
                .await
                .map(Response::Sessions)
                .map_err(CliError::runtime);
        }
        Command::Checks {
            session_id,
            delivery_v1,
            consumer,
            ack,
        } => (session_id, delivery_v1, consumer, ack),
    };
    validate_id(&session_id).map_err(CliError::usage)?;
    let config = load_config(config.as_deref(), debug_terminal).await?;

    if tracing {
        let tracing = config
            .log_path()
            .map_err(std::io::Error::other)
            .and_then(|path| logging::init(&path));
        if let Err(error) = tracing {
            eprintln!("antiburn: file tracing unavailable: {error}");
        }
    }

    if delivery_v1 {
        let consumer =
            consumer.ok_or_else(|| CliError::usage("--delivery-v1 requires --consumer"))?;
        return delivery::lookup(session_id, consumer, ack, config)
            .await
            .map(Response::Delivery)
            .map_err(CliError::runtime);
    }
    let response = checks::lookup(session_id, config)
        .await
        .map_err(CliError::runtime)?;
    tracing::info!(
        event = "checks_lookup_completed",
        session_id = %response.response.session_id,
        check_count = response.response.checks.len(),
        evidence_status = %response.response.evidence.status,
    );

    Ok(Response::Checks(response))
}

async fn load_config(
    path: Option<&std::path::Path>,
    debug_terminal: bool,
) -> Result<config::Config, CliError> {
    if debug_terminal && path.is_none() {
        return config::Config::installed_debug()
            .await
            .map_err(CliError::runtime);
    }
    config::Config::load(path).await.map_err(CliError::runtime)
}

fn validate_id(value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err("session IDs cannot be empty or contain control characters".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::{cli::Cli, validate_id};

    #[test]
    fn checks_command_parses_one_session_id() {
        let cli = Cli::try_parse_from(["antiburn", "checks", "session-123"])
            .expect("checks command should parse");
        assert!(
            matches!(cli.command, super::Command::Checks { session_id, .. } if session_id == "session-123")
        );
    }

    #[test]
    fn config_path_can_override_the_default_json_config() {
        let cli = Cli::try_parse_from([
            "antiburn",
            "--config",
            "/tmp/antiburn-cli.json",
            "checks",
            "session-123",
        ])
        .expect("config option should parse");
        assert_eq!(
            cli.config.as_deref(),
            Some(std::path::Path::new("/tmp/antiburn-cli.json"))
        );
    }

    #[test]
    fn session_id_validation_rejects_only_empty_and_control_values() {
        assert!(validate_id("valid-session_1:2.3/4").is_ok());
        assert!(validate_id("").is_err());
        assert!(validate_id("   ").is_err());
        assert!(validate_id("session\tvalue").is_err());
        assert!(validate_id("session\nvalue").is_err());
    }
    #[test]
    fn delivery_flags_require_the_versioned_mode() {
        assert!(
            Cli::try_parse_from(["antiburn", "checks", "session", "--consumer", "pi:context"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "antiburn",
                "checks",
                "session",
                "--delivery-v1",
                "--ack",
                "receipt"
            ])
            .is_err()
        );
        let cli = Cli::try_parse_from([
            "antiburn",
            "checks",
            "session",
            "--delivery-v1",
            "--consumer",
            "pi:context",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            super::Command::Checks {
                delivery_v1: true,
                consumer: Some(_),
                ..
            }
        ));
    }
}
