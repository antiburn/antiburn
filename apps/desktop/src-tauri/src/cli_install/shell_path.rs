use std::ffi::{CStr, CString, OsStr};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use antiburn_cli_runtime::{append_path_config, read_shell_profile, validate_directory_ancestors};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

const POSIX_BLOCK: &str = r#"
# Antiburn CLI
case ":${PATH-}:" in
  *":$HOME/.local/bin:"*) ;;
  *) export PATH="${PATH:+$PATH:}$HOME/.local/bin" ;;
esac
"#;

const FISH_BLOCK: &str = r#"
# Antiburn CLI
if not contains -- "$HOME/.local/bin" $PATH
    set -gx PATH $PATH "$HOME/.local/bin"
end
"#;

/// Read the account's configured shell when the app starts without SHELL.
pub(super) fn account_shell() -> Option<PathBuf> {
    let mut record = std::mem::MaybeUninit::uninit();
    let mut result = std::ptr::null_mut();
    let mut buffer = [0u8; 16 * 1024];
    // SAFETY: The output pointers refer to writable storage for this call.
    let status = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            record.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        return None;
    }
    // SAFETY: A successful lookup returns a record backed by the live buffer.
    let shell = unsafe { (*result).pw_shell };
    if shell.is_null() {
        return None;
    }
    // SAFETY: The shell is a null-terminated string in the live buffer.
    let shell = unsafe { CStr::from_ptr(shell) };
    let path = PathBuf::from(OsStr::from_bytes(shell.to_bytes()));
    path.is_absolute().then_some(path)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PathStatus {
    Ready,
    Missing,
    Shadowed,
}

enum Startup {
    Profile(PathBuf),
    SystemLoginPath,
}

/// Check command resolution against supported PATH assignments in startup order.
/// Append the bin directory only if requested and it will be used. Never run startup scripts.
pub(super) fn check_path(
    home: &Path,
    shell: &Path,
    config: Option<&Path>,
    command: &Path,
    configure: bool,
) -> Result<PathStatus> {
    check_path_with_login_path(home, shell, config, command, configure, |path| {
        if !cfg!(target_os = "macos") {
            return Ok(path);
        }
        let name = shell
            .file_name()
            .and_then(OsStr::to_str)
            .context("Cannot identify the macOS login shell")?;
        ensure!(
            shell.canonicalize()? == Path::new("/bin").join(name),
            "Cannot verify PATH for a non-system macOS login shell"
        );
        macos_login_path(Path::new("/etc"), name, path)
    })
}

fn check_path_with_login_path(
    home: &Path,
    shell: &Path,
    config: Option<&Path>,
    command: &Path,
    configure: bool,
    login_path: impl Fn(Vec<PathBuf>) -> Result<Vec<PathBuf>>,
) -> Result<PathStatus> {
    use Startup::{Profile, SystemLoginPath};

    ensure!(
        shell.is_absolute(),
        "The configured shell path is not absolute"
    );
    let bin = home.join(".local/bin");
    std::env::join_paths([&bin]).context("The CLI directory cannot be added to PATH")?;
    let (profiles, block) = match shell.file_name().and_then(OsStr::to_str) {
        Some("zsh") => {
            let root = config.unwrap_or(home);
            // Zsh can run a newer compiled profile instead of the text file.
            for name in [".zshenv.zwc", ".zprofile.zwc", ".zshrc.zwc", ".zlogin.zwc"] {
                require_missing_profile(&root.join(name))?;
            }
            let rc = root.join(".zshrc");
            let env = root.join(".zshenv");
            let interactive = vec![Profile(env.clone()), Profile(rc.clone())];
            let login = vec![
                Profile(env),
                SystemLoginPath,
                Profile(root.join(".zprofile")),
                Profile(rc.clone()),
                Profile(root.join(".zlogin")),
            ];
            (vec![(login, rc.clone()), (interactive, rc)], POSIX_BLOCK)
        }
        Some("bash") => {
            let login = bash_profile(home)?;
            let rc = home.join(".bashrc");
            (
                vec![
                    (vec![SystemLoginPath, Profile(login.clone())], login),
                    (vec![Profile(rc.clone())], rc),
                ],
                POSIX_BLOCK,
            )
        }
        Some("fish") => {
            let root = config.map_or_else(|| home.join(".config"), Path::to_path_buf);
            let root = root.join("fish");
            let variables = read_shell_profile(&root.join("fish_variables"))?;
            ensure!(
                !variables.lines().any(|line| line
                    .split_ascii_whitespace()
                    .any(|word| word.starts_with("fish_user_paths:") || word.starts_with("PATH:"))),
                "Fish has saved PATH settings that Desktop cannot verify"
            );
            let rc = root.join("config.fish");
            let mut files = fish_fragments(&root.join("conf.d"))?;
            files.push(rc.clone());
            (
                vec![(files.into_iter().map(Profile).collect(), rc)],
                FISH_BLOCK,
            )
        }
        _ => bail!("Desktop cannot verify PATH for this shell"),
    };

    let name = command.file_name().context("The CLI command has no name")?;
    let expected = command.canonicalize()?;
    let resolve = |startup: &[Startup], append: Option<&Path>| {
        let path = configured_path(startup, home, &bin, block, append, &login_path)?;
        command_status(&path, name, &expected)
    };
    let mut missing = false;
    let mut edits = Vec::new();
    for (files, destination) in &profiles {
        match resolve(files, None)? {
            PathStatus::Ready => continue,
            PathStatus::Shadowed => return Ok(PathStatus::Shadowed),
            PathStatus::Missing => missing = true,
        }
        if !configure {
            continue;
        }
        match resolve(files, Some(destination))? {
            PathStatus::Ready => {}
            PathStatus::Shadowed => return Ok(PathStatus::Shadowed),
            PathStatus::Missing => bail!(
                "A later startup setting removes ~/.local/bin after {}",
                destination.display()
            ),
        }
        if !edits.contains(destination) {
            edits.push(destination.clone());
        }
    }
    if edits.is_empty() {
        return Ok(if missing {
            PathStatus::Missing
        } else {
            PathStatus::Ready
        });
    }
    for path in &edits {
        append_path_config(path, block).with_context(|| {
            format!("Cannot add the CLI directory to PATH in {}", path.display())
        })?;
    }
    for (files, _) in &profiles {
        let status = resolve(files, None)?;
        if status != PathStatus::Ready {
            return Ok(status);
        }
    }
    Ok(PathStatus::Ready)
}

/// Find the first executable in PATH order without running it.
fn command_status(path: &[PathBuf], name: &OsStr, expected: &Path) -> Result<PathStatus> {
    for directory in path {
        let candidate = directory.join(name);
        match std::fs::metadata(&candidate) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        }
        let native_path = CString::new(candidate.as_os_str().as_bytes())?;
        // SAFETY: `native_path` contains a NUL-terminated filesystem path.
        if unsafe { libc::access(native_path.as_ptr(), libc::X_OK) } == 0 {
            return Ok(if candidate.canonicalize()? == expected {
                PathStatus::Ready
            } else {
                PathStatus::Shadowed
            });
        }
    }
    Ok(PathStatus::Missing)
}

fn configured_path(
    startup: &[Startup],
    home: &Path,
    bin: &Path,
    block: &str,
    append: Option<&Path>,
    login_path: &impl Fn(Vec<PathBuf>) -> Result<Vec<PathBuf>>,
) -> Result<Vec<PathBuf>> {
    let mut path = vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")];
    for step in startup {
        let Startup::Profile(file) = step else {
            path = login_path(path)?;
            continue;
        };
        let mut read = || -> Result<()> {
            let mut text = read_shell_profile(file)?;
            ensure!(
                !text
                    .chars()
                    .any(|character| character.is_control() && !matches!(character, '\n' | '\t')),
                "Shell startup file has unsupported line endings or control characters"
            );
            if append == Some(file) && !text.contains(block) {
                text.push_str(block);
            }
            let mut sections = text.split(block);
            apply_assignments(sections.next().unwrap_or_default(), home, &mut path, block)?;
            for section in sections {
                if !path.iter().any(|entry| entry == bin) {
                    path.push(bin.to_owned());
                }
                apply_assignments(section, home, &mut path, block)?;
            }
            Ok(())
        };
        read().with_context(|| format!("Cannot verify PATH settings in {}", file.display()))?;
    }
    Ok(path)
}

/// Model a clean macOS login. Terminal-specific hooks and resumed sessions are outside this probe.
fn macos_login_path(etc: &Path, shell: &str, path: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    verify_macos_login_profiles(etc, shell)?;
    let inherited = std::env::join_paths(path).context("Cannot pass PATH to path_helper")?;
    let output = std::process::Command::new("/usr/libexec/path_helper")
        .arg("-s")
        .env_clear()
        .env("PATH", inherited)
        .output()
        .context("Cannot read the macOS login PATH")?;
    ensure!(
        output.status.success() && output.stderr.is_empty(),
        "Cannot read the macOS login PATH"
    );
    parse_login_path(&output.stdout)
}

/// Check the full system profiles. A custom profile can call path_helper and still change PATH.
fn verify_macos_login_profiles(etc: &Path, shell: &str) -> Result<()> {
    match shell {
        "zsh" => {
            // Apple Open Source tags zsh-84, zsh-84.120.1, and zsh-118.
            verify_stock_profile(
                &etc.join("zprofile"),
                &[
                    "0235d3c1b6cf21e7043fbc98e239ee4bc648048aafaf6be1a94a576300584ef2",
                    "f320016e2cf13573731fbee34f9fe97ba867dd2a31f24893d3120154e9306e92",
                ],
            )?;
            verify_stock_profile(
                &etc.join("zshrc"),
                &[
                    "395fd54f8f263ce5a367326aa088e1d60bacbd2d279d1bc1d412a85a5d32b7f4",
                    "fb5827cb4712b7e7932d438067ec4852c8955a9ff0f55e282473684623ebdfa1",
                    "4d1ab5704f9d167a042fecac0d056c8a79a8ebd71e032d3489536c8db9ffe3e0",
                ],
            )?;
            // Zsh can run a compiled profile in place of the text file.
            for name in [
                "zshenv",
                "zlogin",
                "zshenv.zwc",
                "zprofile.zwc",
                "zshrc.zwc",
                "zlogin.zwc",
            ] {
                require_missing_profile(&etc.join(name))?;
            }
        }
        "bash" => {
            // Apple Open Source tags bash-86.1 and bash-144.
            verify_stock_profile(
                &etc.join("profile"),
                &["a3fe9f414586c0d3cacbe3b6920a09d8718e503bca22e23fef882203bf765065"],
            )?;
            verify_stock_profile(
                &etc.join("bashrc"),
                &[
                    "b514a0f0c517eece8223ad09d5addc9e9a05058e440d0f63f89cc81d07098b73",
                    "444c716ac2ccd9e1e3347858cb08a00d2ea38e8c12fdc5798380dc261e32e9ef",
                ],
            )?;
        }
        _ => bail!("Desktop cannot verify this macOS login shell"),
    }
    Ok(())
}

fn require_missing_profile(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("Cannot check shell profile {}", path.display()))
        }
        Ok(_) => bail!("Unexpected shell profile {}", path.display()),
    }
}

/// Reject profile symlinks. The parent can be macOS's standard /etc directory symlink.
fn verify_stock_profile(path: &Path, expected_digests: &[&str]) -> Result<()> {
    const MAX_PROFILE_BYTES: u64 = 16 * 1024;
    let verify = || -> Result<()> {
        ensure!(
            std::fs::symlink_metadata(path)?.is_file(),
            "System shell profile is redirected or is not a regular file"
        );
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        ensure!(
            file.metadata()?.is_file(),
            "System shell profile is not a regular file"
        );
        let mut bytes = Vec::new();
        file.take(MAX_PROFILE_BYTES + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_PROFILE_BYTES,
            "System shell profile exceeds its size limit"
        );
        let digest: String = Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        ensure!(
            expected_digests.contains(&digest.as_str()),
            "System shell profile has unsupported contents"
        );
        Ok(())
    };
    verify().with_context(|| format!("Cannot verify system shell profile {}", path.display()))
}

fn parse_login_path(output: &[u8]) -> Result<Vec<PathBuf>> {
    let value = std::str::from_utf8(output)?
        .strip_prefix("PATH=\"")
        .and_then(|output| output.strip_suffix("\"; export PATH;\n"))
        .context("Unsupported macOS login PATH output")?;
    // The Apple profiles pass unquoted helper output to eval, which can collapse spaces.
    ensure!(
        !value
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '"' | '\\' | '$' | '`'))
            && !value.contains("  "),
        "Unsupported macOS login PATH output"
    );
    let path: Vec<_> = std::env::split_paths(value).collect();
    ensure!(
        path.iter().all(|entry| entry.is_absolute()),
        "The macOS login PATH contains a relative directory"
    );
    Ok(path)
}

fn apply_assignments(text: &str, home: &Path, path: &mut Vec<PathBuf>, block: &str) -> Result<()> {
    for line in text
        .split_terminator('\n')
        .map(|line| line.trim_matches([' ', '\t']))
    {
        if line.is_empty() || line.starts_with('#') || line == "export PATH" {
            continue;
        }
        let value = if block == FISH_BLOCK {
            line.strip_prefix("set -gx PATH ")
        } else {
            line.strip_prefix("export PATH=")
                .or_else(|| line.strip_prefix("PATH="))
        }
        .context("Only simple PATH assignments can be checked without running startup scripts")?;
        let mut next = Vec::new();
        if block == FISH_BLOCK {
            for token in value.split_ascii_whitespace() {
                let (entry, quote) = path_literal(token)?;
                ensure!(!entry.contains("${"), "Unsupported Fish PATH entry");
                apply_entry(entry, quote, home, path, &mut next)?;
            }
        } else {
            let (value, quote) = path_literal(value)?;
            for entry in value.split(':') {
                apply_entry(entry, quote, home, path, &mut next)?;
            }
        }
        *path = next;
    }
    Ok(())
}

fn path_literal(value: &str) -> Result<(&str, char)> {
    let quote = match value.chars().next() {
        Some(quote @ ('\'' | '"')) => quote,
        _ => return Ok((value, '\0')),
    };
    let literal = value
        .strip_prefix(quote)
        .and_then(|value| value.strip_suffix(quote))
        .context("Invalid PATH assignment")?;
    Ok((literal, quote))
}

fn apply_entry(
    entry: &str,
    quote: char,
    home: &Path,
    previous: &[PathBuf],
    next: &mut Vec<PathBuf>,
) -> Result<()> {
    if quote != '\'' && (entry == "$PATH" || entry == "${PATH}") {
        next.extend(previous.iter().cloned());
    } else if quote != '\''
        && let Some(suffix) = entry
            .strip_prefix("$HOME/")
            .or_else(|| entry.strip_prefix("${HOME}/"))
    {
        ensure!(
            plain_path(suffix, quote),
            "Unsupported home-relative PATH entry"
        );
        next.push(home.join(suffix));
    } else if quote == '\0'
        && let Some(suffix) = entry.strip_prefix("~/")
    {
        ensure!(
            plain_path(suffix, quote),
            "Unsupported home-relative PATH entry"
        );
        next.push(home.join(suffix));
    } else if !entry.is_empty() {
        ensure!(
            entry.starts_with('/') && plain_path(entry, quote),
            "Unsupported PATH entry"
        );
        next.push(PathBuf::from(entry));
    }
    Ok(())
}

fn plain_path(value: &str, quote: char) -> bool {
    value
        .chars()
        .all(|ch| ch.is_alphanumeric() || "/._-+@".contains(ch) || (quote != '\0' && ch == ' '))
}

fn bash_profile(home: &Path) -> Result<PathBuf> {
    for name in [".bash_profile", ".bash_login", ".profile"] {
        let path = home.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(home.join(".bash_profile"))
}

fn fish_fragments(directory: &Path) -> Result<Vec<PathBuf>> {
    match std::fs::symlink_metadata(directory) {
        Ok(_) => validate_directory_ancestors(directory)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let file = entry?.path();
        if file.extension() == Some(OsStr::new("fish")) {
            ensure!(files.len() < 128, "Too many Fish startup files to check");
            files.push(file);
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn executable(directory: &Path) -> PathBuf {
        fs::create_dir_all(directory).unwrap();
        let command = directory.join("antiburn-dev");
        fs::write(&command, b"synthetic command").unwrap();
        fs::set_permissions(&command, fs::Permissions::from_mode(0o700)).unwrap();
        command
    }

    fn check_user_path(
        home: &Path,
        shell: &Path,
        command: &Path,
        configure: bool,
    ) -> Result<PathStatus> {
        check_path_with_login_path(home, shell, None, command, configure, Ok)
    }

    #[test]
    fn repairs_zsh_once_without_replacing_existing_profile() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp
            .path()
            .canonicalize()
            .unwrap()
            .join("home with 'quotes'");
        fs::create_dir(&home).unwrap();
        let startup = home.join(".zshrc");
        let command = executable(&home.join(".local/bin"));
        let shell = Path::new("/bin/zsh");
        let original = "export PATH=/usr/bin:/bin\n# keep this comment";
        fs::write(&startup, original).unwrap();
        fs::set_permissions(&startup, fs::Permissions::from_mode(0o640)).unwrap();

        assert_eq!(
            check_user_path(&home, shell, &command, false).unwrap(),
            PathStatus::Missing
        );
        assert_eq!(fs::read_to_string(&startup).unwrap(), original);
        for _ in 0..2 {
            assert_eq!(
                check_user_path(&home, shell, &command, true).unwrap(),
                PathStatus::Ready
            );
        }
        assert_eq!(
            fs::read_to_string(&startup).unwrap(),
            format!("{original}{POSIX_BLOCK}")
        );
        assert_eq!(
            fs::metadata(&startup).unwrap().permissions().mode() & 0o777,
            0o640
        );

        #[cfg(target_os = "macos")]
        if verify_macos_login_profiles(Path::new("/etc"), "zsh").is_ok() {
            let output = std::process::Command::new("/bin/zsh")
                .args(["-fc", r#". "$1"; printf '%s' "$PATH""#, "fixture"])
                .arg(&startup)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &home)
                .env("ZDOTDIR", &home)
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(
                std::env::split_paths(OsStr::from_bytes(&output.stdout)).collect::<Vec<_>>(),
                [
                    PathBuf::from("/usr/bin"),
                    PathBuf::from("/bin"),
                    home.join(".local/bin")
                ]
            );
        }

        let configured = "export PATH=\"$HOME/.local/bin:/usr/bin:/bin\"\n";
        fs::write(&startup, configured).unwrap();
        assert_eq!(
            check_user_path(&home, shell, &command, true).unwrap(),
            PathStatus::Ready
        );
        assert_eq!(fs::read_to_string(&startup).unwrap(), configured);
    }

    #[test]
    fn preserves_simple_fish_settings_and_checks_both_bash_startup_modes() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let command = executable(&home.join(".local/bin"));
        let fish_config = home.join(".config/fish/config.fish");
        fs::create_dir_all(fish_config.parent().unwrap()).unwrap();
        let configured = "set -gx PATH \"$HOME/.local/bin\" $PATH\n";
        fs::write(&fish_config, configured).unwrap();
        check_user_path(&home, Path::new("/bin/fish"), &command, true).unwrap();
        assert_eq!(fs::read_to_string(&fish_config).unwrap(), configured);

        fs::write(
            home.join(".profile"),
            "export PATH=\"$HOME/.local/bin:$PATH\"\n",
        )
        .unwrap();
        check_user_path(&home, Path::new("/bin/bash"), &command, true).unwrap();
        assert!(!home.join(".bash_profile").exists());
        assert_eq!(
            fs::read_to_string(home.join(".bashrc")).unwrap(),
            POSIX_BLOCK
        );
    }

    #[test]
    fn refuses_scripts_redirected_files_and_later_zsh_resets_without_writes() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let command = executable(&home.join(".local/bin"));
        let shell = Path::new("/bin/zsh");
        let startup = home.join(".zshrc");
        let login = home.join(".zlogin");
        let reset = "export PATH=/usr/bin:/bin\n";
        let script = "touch \"$HOME/executed\"\n";
        fs::write(&login, reset).unwrap();
        assert!(
            check_user_path(&home, shell, &command, true)
                .unwrap_err()
                .to_string()
                .contains(".zshrc")
        );
        assert!(!startup.exists());
        fs::remove_file(&login).unwrap();

        fs::write(&startup, script).unwrap();
        assert!(check_user_path(&home, shell, &command, true).is_err());
        assert_eq!(fs::read_to_string(&startup).unwrap(), script);
        assert!(!home.join("executed").exists());
        fs::remove_file(&startup).unwrap();

        fs::write(&login, script).unwrap();
        symlink(&login, &startup).unwrap();
        assert!(check_user_path(&home, shell, &command, true).is_err());
        assert_eq!(fs::read_to_string(&login).unwrap(), script);
        assert!(fs::symlink_metadata(&startup).unwrap().is_symlink());
        assert!(!home.join("executed").exists());
    }

    #[test]
    fn refuses_crlf_profiles_without_claiming_path_is_configured() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let command = executable(&home.join(".local/bin"));
        let startup = home.join(".zshrc");
        for contents in [
            "export PATH=\"$HOME/.local/bin\"\r\n",
            "export PATH=/usr/bin:/bin\r\n",
        ] {
            fs::write(&startup, contents).unwrap();
            let error = check_user_path(&home, Path::new("/bin/zsh"), &command, true).unwrap_err();
            assert!(format!("{error:#}").contains("unsupported line endings"));
            assert_eq!(fs::read_to_string(&startup).unwrap(), contents);
        }
    }

    #[test]
    fn an_earlier_command_keeps_its_priority_with_or_without_the_managed_directory() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let command = executable(&home.join(".local/bin"));
        let existing = executable(&home.join("other"));
        let startup = home.join(".zshrc");
        for configured in [
            "export PATH=\"$HOME/other:/usr/bin:/bin\"\n",
            "export PATH=\"$HOME/other:$HOME/.local/bin:/usr/bin:/bin\"\n",
        ] {
            fs::write(&startup, configured).unwrap();
            assert_eq!(
                check_user_path(&home, Path::new("/bin/zsh"), &command, true).unwrap(),
                PathStatus::Shadowed
            );
            assert_eq!(fs::read_to_string(&startup).unwrap(), configured);
            assert_eq!(fs::read(&existing).unwrap(), b"synthetic command");
        }
    }

    #[test]
    fn macos_login_path_can_shadow_the_managed_command() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let command = executable(&home.join(".local/bin"));
        let system_bin = home.join("system bin");
        executable(&system_bin);
        let startup = home.join(".zshrc");
        let check = |configure| {
            check_path_with_login_path(
                &home,
                Path::new("/bin/zsh"),
                None,
                &command,
                configure,
                |path| {
                    let inherited = std::env::join_paths(path).unwrap();
                    let output = format!(
                        "PATH=\"{}:{}\"; export PATH;\n",
                        system_bin.display(),
                        inherited.to_str().unwrap()
                    );
                    parse_login_path(output.as_bytes())
                },
            )
            .unwrap()
        };

        assert_eq!(check(true), PathStatus::Shadowed);
        assert!(!startup.exists());

        fs::write(
            home.join(".zshenv"),
            "export PATH=\"$HOME/.local/bin:$PATH\"\n",
        )
        .unwrap();
        fs::write(&startup, POSIX_BLOCK).unwrap();
        assert_eq!(check(false), PathStatus::Shadowed);

        fs::write(&startup, "export PATH=\"$HOME/.local/bin:$PATH\"\n").unwrap();
        assert_eq!(check(false), PathStatus::Ready);
    }

    #[test]
    fn custom_macos_login_profiles_leave_user_profiles_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("home");
        let command = executable(&home.join(".local/bin"));
        let etc = root.join("etc");
        fs::create_dir(&etc).unwrap();
        for (shell, profile, user_profile) in [
            ("zsh", "zprofile", ".zshrc"),
            ("bash", "profile", ".bash_profile"),
        ] {
            let shell_path = Path::new("/bin").join(shell);
            let system_profile = etc.join(profile);
            let startup = home.join(user_profile);
            let original = "# Keep this comment\n";
            fs::write(&startup, original).unwrap();
            let check = |configure| {
                check_path_with_login_path(&home, &shell_path, None, &command, configure, |path| {
                    macos_login_path(&etc, shell, path)
                })
                .unwrap_err()
            };

            for contents in [
                ". /nix/system/login-script\n",
                "if [ -x /usr/libexec/path_helper ]; then\n\
                 eval `/usr/libexec/path_helper -s`\n\
                 fi\n\
                 export PATH=\"/custom/bin:$PATH\"\n",
            ] {
                fs::write(&system_profile, contents).unwrap();
                for configure in [false, true] {
                    let error = format!("{:#}", check(configure));
                    assert!(error.contains(profile) && error.contains("unsupported contents"));
                }
            }

            let target = etc.join(format!("{profile}.custom"));
            fs::rename(&system_profile, &target).unwrap();
            symlink(&target, &system_profile).unwrap();
            assert!(format!("{:#}", check(true)).contains("redirected"));
            fs::remove_file(target).unwrap();
            assert!(format!("{:#}", check(true)).contains("redirected"));

            assert_eq!(fs::read_to_string(startup).unwrap(), original);
            assert!(!home.join(".bashrc").exists());
        }
    }

    #[test]
    fn refuses_login_path_output_that_can_change_when_evaluated() {
        for output in [
            "PATH=\"/usr/bin:$HOME/.local/bin\"; export PATH;\n",
            "PATH=\"/usr/bin:/opt/two  spaces/bin\"; export PATH;\n",
            "PATH=\"/usr/bin:relative\"; export PATH;\n",
            "PATH=\"/usr/bin:\"; export PATH;\n",
        ] {
            assert!(parse_login_path(output.as_bytes()).is_err());
        }
    }

    #[test]
    fn leaves_user_zsh_profiles_with_compiled_companions_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let command = executable(&home.join(".local/bin"));
        let config = home.join("zsh-config");
        fs::create_dir(&config).unwrap();
        let startup = config.join(".zshrc");
        let original = "# Keep this comment\n";
        fs::write(&startup, original).unwrap();

        for name in [".zshenv.zwc", ".zprofile.zwc", ".zshrc.zwc", ".zlogin.zwc"] {
            let compiled = config.join(name);
            fs::write(&compiled, b"synthetic compiled profile").unwrap();
            let error = check_path_with_login_path(
                &home,
                Path::new("/bin/zsh"),
                Some(&config),
                &command,
                true,
                Ok,
            )
            .unwrap_err();
            assert!(error.to_string().contains(name));
            assert_eq!(fs::read_to_string(&startup).unwrap(), original);
            fs::remove_file(compiled).unwrap();
        }
    }
}
