//! Exact Git command forms and credential-free endpoint spelling.

const MAX_URL_BYTES: usize = 4096;
const MAX_REMOTE_OUTPUT_BYTES: usize = 64 * 1024;

pub(super) enum GitAction {
    ReadRemotes,
    Fetch(String),
}

/// Accept one simple command. Quoting, redirects, environment overrides,
/// multiple commands, directory changes and remote nicknames do not qualify.
pub(super) fn action(command: &str) -> Option<GitAction> {
    if command.len() > MAX_URL_BYTES + 32
        || !command
            .bytes()
            .all(|byte| byte == b' ' || byte.is_ascii_graphic())
    {
        return None;
    }
    let mut words = command.split_ascii_whitespace();
    match (words.next(), words.next(), words.next(), words.next()) {
        (Some("git"), Some("remote"), Some("-v"), None) => Some(GitAction::ReadRemotes),
        (Some("git"), Some("fetch"), Some(url), None) if safe_endpoint(url) => {
            Some(GitAction::Fetch(url.to_owned()))
        }
        _ => None,
    }
}

/// Read exactly one fetch `origin` from complete Git output. A different push
/// URL or extra remotes are valid. An ambiguous or unsupported origin is absent.
pub(super) fn fetch_origin(stdout: &str) -> Option<&str> {
    if stdout.len() > MAX_REMOTE_OUTPUT_BYTES {
        return None;
    }
    let mut origin = None;
    for line in stdout.lines() {
        let (name, value) = line.split_once('\t')?;
        let (url, operation) = value.rsplit_once(' ')?;
        if name.is_empty()
            || !name.bytes().all(|byte| byte.is_ascii_graphic())
            || url.is_empty()
            || url.chars().any(char::is_control)
            || !matches!(operation, "(fetch)" | "(push)")
        {
            return None;
        }
        if name == "origin" && operation == "(fetch)" {
            if origin.is_some() || !safe_endpoint(url) {
                return None;
            }
            origin = Some(url);
        }
    }
    origin
}

/// Preserve the full endpoint and path for the host's exact origin matcher.
/// This subset permits HTTPS, SSH and SCP-style endpoints without credentials,
/// URL encoding, IPv6, or local file paths.
fn safe_endpoint(value: &str) -> bool {
    if value.len() > MAX_URL_BYTES {
        return false;
    }
    let parsed = if let Some(rest) = value.strip_prefix("https://") {
        rest.split_once('/')
            .and_then(|(host, path)| Some((host_port(host)?, path)))
    } else if let Some(rest) = value.strip_prefix("ssh://") {
        rest.split_once('/').and_then(|(authority, path)| {
            let (user, host) = authority.split_once('@')?;
            valid_name(user).then_some((host_port(host)?, path))
        })
    } else {
        value.split_once(':').and_then(|(authority, path)| {
            let (user, host) = authority.split_once('@')?;
            valid_name(user).then_some((host, path))
        })
    };
    parsed.is_some_and(|(host, path)| {
        host.contains('.')
            && host.split('.').all(|label| {
                !label.starts_with('-')
                    && !label.ends_with('-')
                    && !label.is_empty()
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
            && path.split('/').all(valid_name)
    })
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn host_port(authority: &str) -> Option<&str> {
    match authority.split_once(':') {
        Some((host, port)) => (!port.starts_with('0')
            && port.bytes().all(|byte| byte.is_ascii_digit())
            && port.parse::<u16>().ok()? > 0)
            .then_some(host),
        None => Some(authority),
    }
}
