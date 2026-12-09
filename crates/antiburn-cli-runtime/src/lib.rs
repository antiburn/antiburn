mod lifecycle;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod shell_profile;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use lifecycle::TerminalLink;
pub use lifecycle::{
    CliInstallState, CliRuntime, Installation, Manifest, RuntimeDigestCache, RuntimeUnavailable,
    file_name, validate_directory_ancestors, validate_owned_file,
};
#[cfg(unix)]
pub use shell_profile::{append_path_config, read_shell_profile};

pub const TARGET: &str = env!("ANTIBURN_CLI_RUNTIME_TARGET");
