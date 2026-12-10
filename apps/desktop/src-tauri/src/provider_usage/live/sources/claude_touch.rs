//! Delegate an expired Claude credential's refresh to the Claude CLI itself.
//!
//! # Why a touch, and why the CLI
//!
//! [`super::anthropic_fetch`] never refreshes the token it reads. Anthropic
//! rotates refresh tokens on redemption, and a background reader that
//! redeemed one would corrupt a credential store it does not own. The tool
//! that owns the token's lifecycle is the `claude` CLI — so when every
//! carrier has expired, this module makes *the CLI* refresh and persist its
//! own credential: it spawns `claude` in a PTY, types the lightweight
//! `/status` command — which triggers a token refresh without a model
//! request — and tears the process down again. No token of the CLI's is ever
//! redeemed, written, or held here.
//!
//! # Why a PTY, and why this crate
//!
//! The CLI refreshes its credential when it runs interactively; piped stdio
//! puts it in a non-interactive mode that does not. Nothing already in the
//! tree can allocate a PTY — `antiburn_local::platform::process` builds
//! pipe-backed children only — so this module uses `portable-pty`, the
//! smallest maintained crate that covers both PTYs this app ships to
//! (`openpty` on macOS, ConPTY on Windows) behind one interface.
//!
//! # Verification: poll metadata, never the secret
//!
//! The PTY gives no structured completion signal, so poll-until-stable is the
//! primary verification mechanism. The carrier is fingerprinted before the
//! spawn, then polled until *quiescent*: changed from the pre-spawn
//! fingerprint **and** re-observed unchanged for [`STABLE_POLLS`] consecutive
//! polls, because the CLI may write more than once and the first change must
//! not be trusted. Verification has a wall-clock deadline of
//! [`MAX_VERIFY_DURATION`] and a secondary cap of [`MAX_POLLS`] polls. The
//! polls share one deadline, so repeated metadata retries cannot extend
//! verification. When verification ends, Antiburn stops the child if it is
//! still running and releases the PTY.
//!
//! The fingerprint is **metadata only**. On macOS it comes from
//! `security find-generic-password` *without* `-w`, which returns item
//! attributes (including the modification date) and never hits the item's
//! access-control list — so the polling loop cannot raise a Keychain prompt,
//! by construction, no matter how often it runs. The credentials-file
//! carrier is fingerprinted by content hash; files have no prompt to avoid.
//! The secret itself is read exactly once, by the caller, after the change
//! has settled.
//!
//! # The gate
//!
//! One expired credential must not spawn PTYs repeatedly. [`TouchGate`]
//! holds a minutes-scale cooldown between attempts — [`TOUCH_COOLDOWN`] for
//! a user-initiated check and the longer [`BACKGROUND_TOUCH_COOLDOWN`] for a
//! background check — plus in-flight dedup, and a *terminal* state: when a
//! settled refresh still produced a dead credential, the CLI's refresh token
//! itself is bad (`invalid_grant`), waiting will not fix it, and the touch
//! stays blocked until the credential material on disk changes — that is,
//! until the reader runs `claude` and signs in again.
//!
//! An unchanged attempt remains recoverable. Offline operation and slow CLI
//! startup do not prove that a refresh token is invalid.
//!
//! # Retrying an attribute read
//!
//! An attribute read can fail for a short time, for example while the CLI
//! writes the item. [`with_retries_until`] retries such a read with a short
//! backoff ([`RETRY_DELAYS`]) inside a bounded deadline.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize};

use super::cli_locator;

mod screen;

/// The floor under the verification poll interval. Each macOS poll spawns a
/// `security` subprocess; anything faster turns verification into a
/// subprocess storm.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// The wall-clock budget for one fingerprint read and the verification loop.
const MAX_VERIFY_DURATION: Duration = Duration::from_secs(15);

/// A secondary cap on verification polls. The wall-clock deadline also ends
/// verification when metadata reads take longer than the poll interval.
const MAX_POLLS: u32 = 30;

/// How many consecutive polls a changed fingerprint must be re-observed
/// unchanged before it counts as settled — about two seconds. The CLI may
/// write the carrier more than once; the first change is never accepted.
const STABLE_POLLS: u32 = 4;

/// The wait between attempts, whatever the caller's own `max_age` says.
///
/// Modeled on `cooldown.rs`'s floor/ceiling pattern, but fixed rather than
/// derived: a touch costs a PTY, a subprocess per verification poll, and up
/// to fifteen seconds of deadline, so even the popover's eager polling gets
/// exactly one attempt per five minutes.
pub(super) const TOUCH_COOLDOWN: Duration = Duration::from_secs(5 * 60);

/// The wait between attempts that background checks start.
///
/// The background monitor checks every five minutes. A longer wait keeps a
/// login that does not recover from a PTY spawn on every tick. A
/// user-initiated check still uses [`TOUCH_COOLDOWN`].
pub(super) const BACKGROUND_TOUCH_COOLDOWN: Duration = Duration::from_secs(10 * 60);

/// The waits before each retry of a failed attribute read. Three retries
/// follow the first attempt, so a read is tried four times in total.
pub(super) const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_millis(1000),
];

/// Run `attempt` until it returns a value, at most once plus once per
/// [`RETRY_DELAYS`] entry. `sleep` waits before each retry; a test supplies
/// a sleep that returns at once.
///
/// `Err` holds the number of attempts that failed.
#[cfg(test)]
fn with_retries<T>(sleep: &dyn Fn(Duration), attempt: impl FnMut() -> Option<T>) -> Result<T, u32> {
    with_retries_until(Instant::now() + Duration::from_secs(10), sleep, attempt)
}

/// Run `attempt` with the same retry schedule, but stop at `deadline`.
///
/// Callers must bound any blocking work inside `attempt`. `Err` holds the
/// number of attempts that failed or started before the deadline.
pub(super) fn with_retries_until<T>(
    deadline: Instant,
    sleep: &dyn Fn(Duration),
    mut attempt: impl FnMut() -> Option<T>,
) -> Result<T, u32> {
    let mut attempts = 0_u32;
    loop {
        if Instant::now() >= deadline {
            return Err(attempts);
        }
        attempts += 1;
        let result = attempt();
        if Instant::now() >= deadline {
            return Err(attempts);
        }
        if let Some(value) = result {
            return Ok(value);
        }
        let Some(delay) = RETRY_DELAYS.get((attempts - 1) as usize) else {
            return Err(attempts);
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(attempts);
        }
        sleep((*delay).min(remaining));
    }
}

/// How one touch attempt runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchRequest {
    /// The wait since the last attempt before a new attempt may start.
    pub cooldown: Duration,
}

/// An opaque, metadata-only summary of the credential carrier's state.
///
/// Equal fingerprints mean the observed parts have not changed. The value
/// never contains the secret. See the module's verification section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint(pub String);

impl Fingerprint {
    const UNREADABLE_FILE: &str = "file:unreadable";

    /// An unreadable file can leave the Keychain observable, but it cannot
    /// confirm that the whole carrier is unchanged.
    fn can_confirm_unchanged(&self) -> bool {
        !self.0.split(';').any(|part| part == Self::UNREADABLE_FILE)
    }
}

/// A process that the verifier checks and releases when the touch ends.
pub trait TouchChild {
    /// Check the process without waiting. Return false if its state is unknown.
    fn has_exited(&mut self) -> bool;

    /// Stop a running child and release its PTY. Do not signal a reaped child.
    /// Callers can repeat this after cleanup.
    fn kill(&mut self);
}

/// Everything the touch needs from the outside world, as a trait so a test
/// supplies a scripted world — the same seam `anthropic_fetch`'s
/// `AnthropicTransport` gives that source.
pub trait TouchEnvironment: Send + Sync {
    /// Whether the `claude` binary exists to be touched at all.
    fn binary_present(&self) -> bool;

    /// The carrier's current metadata fingerprint, or `None` when the
    /// carrier cannot be observed by `deadline`. Use the deadline to bound
    /// retries and subprocess reads. The touch needs a fingerprint to start.
    fn fingerprint(&self, deadline: Instant) -> Option<Fingerprint>;

    /// Start the PTY touch. Send input only before the verification deadline.
    /// `None` means the spawn itself failed.
    fn spawn(&self, deadline: Instant) -> Option<Box<dyn TouchChild>>;

    /// Wait between verification polls. A test's world makes this free.
    fn sleep(&self, interval: Duration);
}

/// What one touch attempt concluded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TouchOutcome {
    /// The carrier changed from its pre-spawn fingerprint and settled at the
    /// named one. The caller may now read the secret — once.
    Settled(Fingerprint),
    /// No `claude` binary exists to spawn. Nothing here can refresh the
    /// credential.
    CliMissing,
    /// The carrier still matches a refresh that produced a dead credential.
    /// Only a new sign-in changes this.
    Terminal,
    /// The gate, missing metadata, or a launch failure blocked the touch,
    /// or the child exited without changing the carrier. The cooldown still applies.
    Skipped,
    /// The CLI ran, but the material did not change and settle inside the
    /// deadline. The credential is exactly as expired as it was.
    NotRefreshed,
}

/// Run one gated touch attempt end to end: probe, fingerprint, spawn,
/// verify, tear down.
///
/// The child is killed as soon as verification concludes, settled or not —
/// [`MAX_VERIFY_DURATION`] caps its verification lifetime.
pub fn touch(
    env: &dyn TouchEnvironment,
    gate: &TouchGate,
    request: TouchRequest,
    credential: &Fingerprint,
) -> TouchOutcome {
    if !gate.reserve(request.cooldown, Some(credential)) {
        return TouchOutcome::Skipped;
    }
    let _flight = Flight(gate);
    touch_reserved(env, gate)
}

/// Start an owner-only refresh without holding collection or source locks.
pub fn schedule(
    env: Arc<dyn TouchEnvironment>,
    gate: TouchGate,
    request: TouchRequest,
    credential: Fingerprint,
    completed: impl FnOnce(&TouchOutcome) + Send + 'static,
) {
    if !gate.reserve(request.cooldown, Some(&credential)) {
        completed(&TouchOutcome::Skipped);
        return;
    }
    let worker_gate = gate.clone();
    if std::thread::Builder::new()
        .name("claude-refresh".into())
        .spawn(move || {
            let _flight = Flight(&worker_gate);
            let outcome = touch_reserved(env.as_ref(), &worker_gate);
            completed(&outcome);
            super::claude_login::lock(&worker_gate.inner).completed = Some((credential, outcome));
        })
        .is_err()
    {
        gate.finish();
    }
}

struct Flight<'a>(&'a TouchGate);
impl Drop for Flight<'_> {
    fn drop(&mut self) {
        self.0.finish();
    }
}

impl TouchOutcome {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Settled(_) => "refreshed",
            Self::CliMissing => "cli_missing",
            Self::Terminal => "sign_in_required",
            Self::Skipped => "gated",
            Self::NotRefreshed => "unchanged",
        }
    }
}

fn touch_reserved(env: &dyn TouchEnvironment, gate: &TouchGate) -> TouchOutcome {
    let deadline = Instant::now() + MAX_VERIFY_DURATION;
    if !env.binary_present() {
        log_touch_outcome("cli_missing");
        return TouchOutcome::CliMissing;
    }
    let Some(before) = env.fingerprint(deadline) else {
        log_touch_outcome("metadata_unavailable");
        return TouchOutcome::Skipped;
    };
    if gate.is_terminal(&before) {
        log_touch_outcome("terminal");
        return TouchOutcome::Terminal;
    }
    let Some(mut child) = env.spawn(deadline) else {
        log_touch_outcome("spawn_failed");
        return TouchOutcome::Skipped;
    };
    let outcome = verify(env, child.as_mut(), &before, deadline);
    child.kill();
    outcome
}

fn log_touch_outcome(outcome: &'static str) {
    ::tracing::debug!(event = "claude_refresh_outcome", outcome);
}

/// Poll the carrier until it is quiescent: changed from `before` and
/// re-observed unchanged for [`STABLE_POLLS`] consecutive polls. Skip
/// verification if the child has exited and the carrier has not changed.
fn verify(
    env: &dyn TouchEnvironment,
    child: &mut dyn TouchChild,
    before: &Fingerprint,
    deadline: Instant,
) -> TouchOutcome {
    let mut last: Option<Fingerprint> = None;
    let mut stable = 0_u32;
    for _ in 0..MAX_POLLS {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        env.sleep(POLL_INTERVAL.min(remaining));
        if Instant::now() >= deadline {
            break;
        }
        // Check the child first so this read includes writes it made before exit.
        let child_exited = child.has_exited();
        let current = env.fingerprint(deadline);
        if Instant::now() >= deadline {
            break;
        }
        match current {
            Some(current) if current != *before => {
                if last.as_ref() == Some(&current) {
                    stable += 1;
                    if stable >= STABLE_POLLS {
                        log_touch_outcome("settled");
                        return TouchOutcome::Settled(current);
                    }
                } else {
                    stable = 0;
                    last = Some(current);
                }
            }
            Some(current) if child_exited && current.can_confirm_unchanged() => {
                log_touch_outcome("child_exited");
                return TouchOutcome::Skipped;
            }
            _ => {
                stable = 0;
                last = None;
            }
        }
    }
    log_touch_outcome("verification_timeout");
    TouchOutcome::NotRefreshed
}

/// The cooldown, dedup, and terminal state one source's touches share.
#[derive(Default, Clone)]
pub struct TouchGate {
    inner: Arc<Mutex<GateInner>>,
}

#[derive(Default)]
struct GateInner {
    /// Whether a touch is running right now. Belt over the cooldown's
    /// braces: the caller's own `Cooldown::poll` already serializes fetches,
    /// but this gate must hold on its own.
    in_flight: bool,
    last_attempt: Option<Instant>,
    /// The settled fingerprint of a refresh that still produced a dead
    /// credential — an `invalid_grant`-style terminal failure. While the
    /// carrier still matches it, no touch runs: the fix is signing in with
    /// the CLI, not another touch.
    terminal: Option<Fingerprint>,
    scheduled_credential: Option<Fingerprint>,
    completed: Option<(Fingerprint, TouchOutcome)>,
}

impl TouchGate {
    pub fn new() -> TouchGate {
        TouchGate::default()
    }

    pub fn completed(&self, credential: &Fingerprint) -> Option<TouchOutcome> {
        super::claude_login::lock(&self.inner)
            .completed
            .as_ref()
            .filter(|(marker, _)| marker == credential)
            .map(|(_, outcome)| outcome.clone())
    }

    /// Whether a touch may start against the carrier's current fingerprint.
    /// `true` claims the in-flight slot and stamps the attempt.
    #[cfg(test)]
    fn begin(&self, before: &Fingerprint, cooldown: Duration) -> bool {
        !self.is_terminal(before) && self.reserve(cooldown, None)
    }

    fn reserve(&self, cooldown: Duration, credential: Option<&Fingerprint>) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.in_flight {
            return false;
        }
        if let Some(credential) = credential
            && inner.scheduled_credential.as_ref() != Some(credential)
        {
            // A replacement login must not inherit the previous login's cooldown.
            inner.last_attempt = None;
            inner.scheduled_credential = Some(credential.clone());
        }
        if inner.last_attempt.is_some_and(|at| at.elapsed() < cooldown) {
            return false;
        }
        inner.in_flight = true;
        inner.completed = None;
        inner.last_attempt = Some(Instant::now());
        true
    }

    /// Release the in-flight slot. The attempt stamp stays: settled or not,
    /// the next touch waits out the cooldown.
    fn finish(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.in_flight = false;
    }

    /// Whether the carrier still matches a refresh that produced a dead
    /// credential — see [`GateInner::terminal`].
    fn is_terminal(&self, before: &Fingerprint) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .terminal
            .as_ref()
            == Some(before)
    }

    /// Record that the refresh settled at `fingerprint` and still produced a
    /// dead credential. Touches stay blocked while the carrier matches it —
    /// see [`GateInner::terminal`].
    pub fn mark_terminal(&self, fingerprint: Fingerprint) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.terminal = Some(fingerprint);
    }

    /// Clear the terminal block after the login works again.
    pub fn clear_terminal(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.terminal = None;
    }

    #[cfg(test)]
    pub fn wait_for_worker(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while super::claude_login::lock(&self.inner).in_flight {
            assert!(Instant::now() < deadline, "refresh worker did not finish");
            std::thread::yield_now();
        }
    }

    /// Whether the gate blocks any material.
    #[cfg(test)]
    pub fn is_terminal_for_test(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .terminal
            .is_some()
    }

    /// Backdate the cooldown so a test can attempt again immediately — the
    /// same trick `cooldown.rs`'s own tests use. Terminal state is kept.
    #[cfg(test)]
    pub fn open_cooldown_for_test(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.last_attempt = None;
    }
}

/// The production environment: the reader's real `PATH`, real carriers, and
/// a real PTY.
pub struct CliTouchEnvironment {
    /// The `.credentials.json` carrier this environment fingerprints,
    /// matching the path the owning source reads.
    credentials_path: Option<std::path::PathBuf>,
}

/// The binary the touch spawns — the CLI that owns the credential.
pub(super) const CLAUDE_BINARY: &str = "claude";

/// Let the trust menu finish drawing before sending an arrow key.
/// The CLI can read an early arrow key as Esc and exit.
const TRUST_SETTLE: Duration = Duration::from_secs(1);

const DOWN: &[u8] = b"\x1b[B";
const UP: &[u8] = b"\x1b[A";
const ENTER: &[u8] = b"\r";

/// Select the platform's temporary root for a refresh attempt.
#[cfg(windows)]
fn touch_temp_root() -> io::Result<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|path| std::path::PathBuf::from(path).join("Temp"))
        .ok_or_else(|| io::Error::other("local application data folder is unavailable"))
}

#[cfg(not(windows))]
fn touch_temp_root() -> io::Result<std::path::PathBuf> {
    Ok(std::env::temp_dir())
}

/// Create an empty folder for this child. Keep it until the child exits.
///
/// Claude reads its starting folder and may load project settings from it.
/// Use exclusive creation so the touch never trusts a pre-existing folder.
fn touch_working_dir(root: &Path) -> io::Result<tempfile::TempDir> {
    let root = root.canonicalize()?;
    check_temp_directory(&root)?;

    let mut builder = tempfile::Builder::new();
    builder.prefix("antiburn-claude-touch-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(root)
}

/// Reject Git project paths because Claude can trust the whole repository.
/// On Unix, also reject parents that another local user can replace.
fn check_temp_directory(root: &Path) -> io::Result<()> {
    #[cfg(unix)]
    // SAFETY: geteuid takes no arguments and does not have any preconditions.
    let user = unsafe { libc::geteuid() };

    for dir in root.ancestors() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;

            let metadata = dir.metadata()?;
            let mode = metadata.mode();
            let trusted_owner = metadata.uid() == user || metadata.uid() == 0;
            let replaceable = mode & 0o022 != 0 && mode & 0o1000 == 0;
            if !trusted_owner || replaceable {
                return Err(io::Error::other("unsafe parent for Claude touch folder"));
            }
        }
        match dir.join(".git").symlink_metadata() {
            Ok(_) => {
                ::tracing::warn!(
                    "Claude refresh skipped: the temporary folder is inside a Git repository"
                );
                return Err(io::Error::other(
                    "Claude touch folder is inside a repository",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Give the workspace path room to fit on one row. Claude can remove a
/// space when it wraps at that space, which makes the path ambiguous.
fn touch_pty_size(workspace: &Path) -> PtySize {
    let size = PtySize::default();
    let max_cols = screen::MAX_SCREEN_CELLS / usize::from(size.rows);
    let path_cols = workspace.as_os_str().len().saturating_add(4);
    let path_cols = u16::try_from(path_cols.min(max_cols)).expect("bounded startup screen width");
    PtySize {
        cols: size.cols.max(path_cols),
        ..size
    }
}

/// Build a command that fails if it cannot enter the workspace.
///
/// portable-pty falls back to the home folder if the working folder vanishes.
/// On Unix, enter the workspace again before replacing the shell with Claude.
/// On Windows, the caller holds the directory open through the spawn.
fn touch_command(binary: &Path, workspace: &Path) -> CommandBuilder {
    #[cfg(unix)]
    let mut command = {
        let mut command = CommandBuilder::new("/bin/sh");
        command.args([
            "-c",
            "CDPATH= command cd -P \"$1\" && shift && exec \"$@\"",
            "antiburn-claude-touch",
        ]);
        command.arg(workspace);
        command.arg(binary);
        command
    };
    #[cfg(not(unix))]
    let mut command = CommandBuilder::new(binary);
    command.cwd(workspace);
    // Project settings can come from parent folders, even if the workspace is empty.
    command.args(["--setting-sources", "user"]);
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
    ] {
        command.env_remove(name);
    }
    if let Some(parent) = workspace.parent() {
        command.env("GIT_CEILING_DIRECTORIES", parent);
    }
    command.env("TERM", "xterm-256color");
    // This hidden CLI needs the visual input box to detect readiness.
    command.env("CLAUDE_AX_SCREEN_READER", "0");
    command.env("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN", "1");
    command
}

/// Move toward Yes or confirm it when the current menu shows it selected.
/// The menu must name the private workspace, including when its path wraps.
fn trust_dialog_key(screen: &str, workspace: &Path) -> Option<&'static [u8]> {
    let mut yes = None;
    let mut no = None;
    for (row, line) in screen.lines().enumerate() {
        let line = line.trim();
        let selection = line.strip_prefix(['❯', '>']);
        let label = selection.unwrap_or(line).trim_start();
        let label = label
            .strip_prefix("1.")
            .or_else(|| label.strip_prefix("2."))
            .unwrap_or(label)
            .trim_start();
        if !label.starts_with("Yes,") && !label.starts_with("No,") {
            continue;
        }
        match label.split_whitespace().collect::<String>().as_str() {
            "Yes,Itrustthisfolder" | "Yes,proceed" => yes = Some((row, selection.is_some())),
            "No,exit" => no = Some((row, selection.is_some())),
            _ => {}
        }
    }
    let (yes_row, yes_selected) = yes?;
    let (no_row, no_selected) = no?;
    if !trust_workspace_matches(screen, workspace) {
        return None;
    }
    match (yes_selected, no_selected) {
        (true, false) => Some(ENTER),
        (false, true) if yes_row < no_row => Some(UP),
        (false, true) => Some(DOWN),
        _ => None,
    }
}

/// Compare the path below Claude's workspace heading. Join only its path
/// rows because the CLI wraps long paths and leaves a blank row after them.
fn trust_workspace_matches(screen: &str, workspace: &Path) -> bool {
    let displayed: String = screen
        .lines()
        .map(str::trim)
        .skip_while(|line| {
            !matches!(
                *line,
                "Accessing workspace:" | "Do you trust the files in this folder?"
            )
        })
        .skip(1)
        .skip_while(|line| line.is_empty())
        .take_while(|line| !line.is_empty())
        .collect();
    // A replacement character can hide a difference in the displayed path.
    if displayed.contains(char::REPLACEMENT_CHARACTER) {
        return false;
    }
    if Path::new(&displayed) == workspace {
        return true;
    }
    #[cfg(windows)]
    {
        // canonicalize can add a verbatim prefix that Claude does not display.
        let Some(expected) = workspace
            .to_str()
            .and_then(|path| path.strip_prefix(r"\\?\"))
        else {
            return false;
        };
        if let Some(share) = expected.strip_prefix(r"UNC\") {
            return Path::new(&displayed) == Path::new(&format!(r"\\{share}"));
        }
        Path::new(&displayed) == Path::new(expected)
    }
    #[cfg(not(windows))]
    false
}

/// Match the Claude input box. The trust menu also uses `❯`.
fn prompt_is_ready(screen: &str) -> bool {
    const RULE: &str = "────────";

    let mut above = "";
    let mut input = "";
    for line in screen
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if above.starts_with(RULE)
            && matches!(input.split_whitespace().next(), Some("❯" | ">"))
            && (line.starts_with(RULE) || line.starts_with("? for shortcuts"))
        {
            return true;
        }
        above = input;
        input = line;
    }
    false
}

#[derive(Debug, PartialEq, Eq)]
enum StartupEvent {
    Trust(&'static [u8]),
    Ready,
}

/// Report at most one navigation key and one confirmation, then wait for the input box.
/// Read the rendered screen so cursor movements do not change the option order.
fn watch_startup(
    mut reader: impl Read,
    size: PtySize,
    startup: mpsc::Sender<StartupEvent>,
    listening: &AtomicBool,
    workspace: &Path,
) {
    let Some(mut screen) = screen::StartupScreen::new(size.rows, size.cols) else {
        return;
    };
    let mut buffer = [0; 4096];
    let mut sent_key = None;
    while listening.load(Ordering::Relaxed) {
        let read = match reader.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        if !listening.load(Ordering::Relaxed) || !screen.process(&buffer[..read]) {
            return;
        }
        let Some(text) = screen.take_changed_contents() else {
            continue;
        };
        if let Some(key) = trust_dialog_key(&text, workspace) {
            if sent_key.is_none() || (sent_key != Some(ENTER) && key == ENTER) {
                if startup.send(StartupEvent::Trust(key)).is_err() {
                    return;
                }
                sent_key = Some(key);
            }
        } else if prompt_is_ready(&text) {
            let _ = startup.send(StartupEvent::Ready);
            return;
        }
    }
}

/// Answer the folder-trust menu, if present, before sending `/status`.
/// A timeout or EOF without an input box means the touch sends no command.
fn write_status_when_ready(
    mut writer: impl Write,
    startup: mpsc::Receiver<StartupEvent>,
    deadline: Instant,
    sleep: impl Fn(Duration),
) -> io::Result<()> {
    while let Ok(event) = startup.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        if Instant::now() >= deadline {
            break;
        }
        match event {
            StartupEvent::Trust(key) => {
                if key != ENTER {
                    sleep(TRUST_SETTLE.min(deadline.saturating_duration_since(Instant::now())));
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                writer.write_all(key)?;
                writer.flush()?;
            }
            StartupEvent::Ready => {
                writer.write_all(b"/status\r")?;
                return writer.flush();
            }
        }
    }
    ::tracing::debug!("Claude touch ended before it found the input prompt");
    Ok(())
}

impl CliTouchEnvironment {
    pub fn new(credentials_path: Option<std::path::PathBuf>) -> CliTouchEnvironment {
        CliTouchEnvironment { credentials_path }
    }
}

impl TouchEnvironment for CliTouchEnvironment {
    fn binary_present(&self) -> bool {
        cli_locator::locate(CLAUDE_BINARY).is_some()
    }

    fn fingerprint(&self, deadline: Instant) -> Option<Fingerprint> {
        let mut parts = Vec::new();
        let sleep = |delay| std::thread::sleep(delay);
        #[cfg(target_os = "macos")]
        match keychain_metadata_with_retries_until(deadline, &sleep) {
            Ok(KeychainMetadata::Found(text)) => {
                parts.push(format!("keychain:{:016x}", hash(&text)));
            }
            Ok(KeychainMetadata::Absent) => parts.push("keychain:absent".to_owned()),
            Ok(KeychainMetadata::Unreadable) | Err(_) => return None,
        }
        let file = self.credentials_path.as_deref().map(|path| {
            with_retries_until(deadline, &sleep, || match std::fs::read(path) {
                Ok(bytes) => Some(Some(bytes)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
                Err(_) => None,
            })
        });
        match file {
            Some(Ok(Some(bytes))) => parts.push(format!("file:{:016x}", hash(&bytes))),
            Some(Err(_)) => parts.push(Fingerprint::UNREADABLE_FILE.to_owned()),
            Some(Ok(None)) | None => parts.push("file:absent".to_owned()),
        }
        (Instant::now() < deadline).then(|| Fingerprint(parts.join(";")))
    }

    fn spawn(&self, deadline: Instant) -> Option<Box<dyn TouchChild>> {
        use portable_pty::native_pty_system;

        let (binary, dirs) = cli_locator::locate(CLAUDE_BINARY)?;
        let binary = std::path::absolute(binary).ok()?;
        let dirs = dirs
            .iter()
            .map(std::path::absolute)
            .collect::<io::Result<Vec<_>>>()
            .ok()?;
        let working_dir = match touch_temp_root().and_then(|root| touch_working_dir(&root)) {
            Ok(dir) => dir,
            Err(error) => {
                // Without this folder, portable-pty starts Claude in the home
                // folder. Reads there can trigger macOS privacy prompts.
                ::tracing::debug!(kind = ?error.kind(), "skip Claude touch: no working folder");
                return None;
            }
        };
        let size = touch_pty_size(working_dir.path());
        let pty = native_pty_system().openpty(size).ok()?;
        let mut reader = pty.master.try_clone_reader().ok()?;
        let mut writer = pty.master.take_writer().ok()?;
        let mut command = touch_command(&binary, working_dir.path());
        let workspace = working_dir.path().to_owned();
        // An app started from Finder has a thin `PATH`. The CLI and any
        // `node` it needs must resolve without the reader's shell profile.
        if let Some(path) = cli_locator::child_path(&binary, &dirs) {
            command.env("PATH", path);
        }

        #[cfg(windows)]
        let working_dir_handle = {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };

            // Keep the directory in place until ConPTY starts the child.
            std::fs::OpenOptions::new()
                .access_mode(FILE_LIST_DIRECTORY)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(working_dir.path())
                .ok()?
        };
        let (startup_tx, startup_rx) = mpsc::channel();
        let listening = Arc::new(AtomicBool::new(true));
        let reader_listening = Arc::clone(&listening);
        // Start draining before spawn. ConPTY can wait for output to be read
        // when it closes, even if startup fails.
        std::thread::Builder::new()
            .name("claude-touch-read".into())
            .spawn(move || {
                watch_startup(&mut reader, size, startup_tx, &reader_listening, &workspace);
                let _ = io::copy(&mut reader, &mut io::sink());
            })
            .ok()?;
        let writer_thread = std::thread::Builder::new()
            .name("claude-touch-write".into())
            .spawn(move || {
                // Verification can kill the child and close the PTY at any time.
                let _ =
                    write_status_when_ready(&mut writer, startup_rx, deadline, std::thread::sleep);
                listening.store(false, Ordering::Relaxed);
                writer
            })
            .ok()?;
        let child = pty.slave.spawn_command(command).ok()?;
        #[cfg(windows)]
        drop(working_dir_handle);
        drop(pty.slave);
        Some(Box::new(PtyTouchChild {
            child: Some(child),
            master: Some(pty.master),
            working_dir: Some(working_dir),
            writer_thread: Some(writer_thread),
        }))
    }

    fn sleep(&self, interval: Duration) {
        std::thread::sleep(interval);
    }
}

/// Own the PTY and working folder until the child exits.
struct PtyTouchChild {
    child: Option<Box<dyn portable_pty::Child + Send + Sync>>,
    master: Option<Box<dyn portable_pty::MasterPty + Send>>,
    working_dir: Option<tempfile::TempDir>,
    // The thread returns the writer. Keep its handle until Claude exits
    // because dropping the writer sends an end-of-file character on Unix.
    writer_thread: Option<std::thread::JoinHandle<Box<dyn Write + Send>>>,
}

impl TouchChild for PtyTouchChild {
    fn has_exited(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return true;
        };
        match child.try_wait() {
            Ok(Some(_)) => {}
            #[cfg(unix)]
            Err(error) if error.raw_os_error() == Some(libc::ECHILD) => {}
            _ => return false,
        }
        // Once the child is reaped, its ID can belong to another process.
        self.child.take();
        true
    }

    fn kill(&mut self) {
        self.has_exited();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.master.take();
        self.writer_thread.take();
        self.working_dir.take();
    }
}

impl Drop for PtyTouchChild {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A stable content hash for fingerprinting. Collision resistance is not a
/// requirement — the fingerprint only has to change when the bytes do.
pub(super) fn hash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::hash::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// What one metadata read of the Keychain item found. Mirrors
/// `anthropic_fetch`'s `KeychainRead`, for the `-w`-less read.
#[cfg(target_os = "macos")]
#[derive(Clone)]
pub(super) enum KeychainMetadata {
    Found(Vec<u8>),
    Absent,
    Unreadable,
}

#[cfg(target_os = "macos")]
const KEYCHAIN_METADATA_TIMEOUT: Duration = Duration::from_millis(250);

/// Read the Keychain item's attributes — never its secret.
///
/// `security find-generic-password` without `-w` prints the item's
/// attributes, including its modification date, and does not touch the
/// item's access-control list — so this read can never raise a prompt. The
/// same bounded-subprocess shape as `anthropic_fetch::macos_keychain::read`:
/// a reader thread, a hard deadline, and a kill on timeout.
#[cfg(target_os = "macos")]
pub(super) fn keychain_metadata(deadline: Instant) -> KeychainMetadata {
    keychain_metadata_for_until("Claude Code-credentials", None, deadline)
}

/// Read the Claude item's attributes until `deadline`. `Ok` is never
/// [`KeychainMetadata::Unreadable`]. `Err` holds the failed attempt count.
#[cfg(target_os = "macos")]
pub(super) fn keychain_metadata_with_retries_until(
    deadline: Instant,
    sleep: &dyn Fn(Duration),
) -> Result<KeychainMetadata, u32> {
    with_retries_until(deadline, sleep, || {
        match keychain_metadata_for_until("Claude Code-credentials", None, deadline) {
            KeychainMetadata::Unreadable => None,
            metadata => Some(metadata),
        }
    })
}

/// Retry `read` while it reports [`KeychainMetadata::Unreadable`].
#[cfg(target_os = "macos")]
pub(super) fn retry_metadata(
    sleep: &dyn Fn(Duration),
    mut read: impl FnMut() -> KeychainMetadata,
) -> Result<KeychainMetadata, u32> {
    with_retries_until(
        Instant::now() + Duration::from_millis(750),
        sleep,
        || match read() {
            KeychainMetadata::Unreadable => None,
            metadata => Some(metadata),
        },
    )
}

/// Read attributes for the selected service and account without requesting the secret.
#[cfg(target_os = "macos")]
pub(super) fn keychain_metadata_for(service: &str, account: Option<&str>) -> KeychainMetadata {
    keychain_metadata_for_until(service, account, Instant::now() + KEYCHAIN_METADATA_TIMEOUT)
}

#[cfg(target_os = "macos")]
fn keychain_metadata_for_until(
    service: &str,
    account: Option<&str>,
    deadline: Instant,
) -> KeychainMetadata {
    use std::io::Read as _;
    use std::process::Stdio;
    use std::sync::mpsc;

    /// Attributes are a few hundred bytes; cap the read defensively.
    const MAX_BYTES: usize = 64 * 1024;
    /// `errSecItemNotFound`, the same exit the secret read classifies.
    const ITEM_NOT_FOUND_EXIT_CODE: i32 = 44;

    let deadline = deadline.min(Instant::now() + KEYCHAIN_METADATA_TIMEOUT);
    if Instant::now() >= deadline {
        return KeychainMetadata::Unreadable;
    }
    let mut child = match keychain_metadata_command(service, account)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return KeychainMetadata::Unreadable,
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return KeychainMetadata::Unreadable;
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::with_capacity(4096);
        let mut chunk = [0_u8; 4096];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    buffer.extend_from_slice(&chunk[..read]);
                    if buffer.len() > MAX_BYTES {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(buffer);
    });
    let bytes = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(bytes) => bytes,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return KeychainMetadata::Unreadable;
        }
    };
    let Some(status) = wait_for_child_until(&mut child, deadline) else {
        return KeychainMetadata::Unreadable;
    };
    if !status.success() {
        return if status.code() == Some(ITEM_NOT_FOUND_EXIT_CODE) {
            KeychainMetadata::Absent
        } else {
            KeychainMetadata::Unreadable
        };
    }
    if bytes.len() > MAX_BYTES {
        return KeychainMetadata::Unreadable;
    }
    KeychainMetadata::Found(bytes)
}

#[cfg(target_os = "macos")]
fn wait_for_child_until(
    child: &mut std::process::Child,
    deadline: Instant,
) -> Option<std::process::ExitStatus> {
    loop {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                return (Instant::now() < deadline).then_some(status);
            }
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

#[cfg(target_os = "macos")]
fn keychain_metadata_command(service: &str, account: Option<&str>) -> std::process::Command {
    let mut command = antiburn_local::platform::process::headless_std_command("security");
    command.args(["find-generic-password", "-s", service]);
    if let Some(account) = account {
        command.args(["-a", account]);
    }
    command
}

#[cfg(test)]
#[path = "tests/claude_touch_pty_tests.rs"]
mod pty_tests;

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    const REQUEST: TouchRequest = TouchRequest {
        cooldown: TOUCH_COOLDOWN,
    };

    fn touch(env: &dyn TouchEnvironment, gate: &TouchGate, request: TouchRequest) -> TouchOutcome {
        super::touch(env, gate, request, &Fingerprint("cached-login".into()))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn metadata_commands_select_attributes_without_requesting_secrets() {
        for (service, account, expected) in [
            (
                "Claude Code-credentials",
                None,
                vec!["find-generic-password", "-s", "Claude Code-credentials"],
            ),
            (
                "gemini",
                Some("antigravity"),
                vec!["find-generic-password", "-s", "gemini", "-a", "antigravity"],
            ),
        ] {
            let command = keychain_metadata_command(service, account);
            assert_eq!(command.get_program(), "security");
            assert_eq!(command.get_args().collect::<Vec<_>>(), expected);
        }
    }

    /// A scripted world: each `fingerprint` call pops the next value, and
    /// the last value repeats once the script runs out.
    struct ScriptedEnv {
        binary_present: bool,
        script: Mutex<Vec<Fingerprint>>,
        polls: AtomicUsize,
        deadlines: Mutex<Vec<Instant>>,
        spawns: AtomicUsize,
        spawn_fails: bool,
        child_exits: bool,
        killed: std::sync::Arc<AtomicBool>,
    }

    impl ScriptedEnv {
        fn new(script: &[&str]) -> ScriptedEnv {
            let mut script: Vec<Fingerprint> = script
                .iter()
                .map(|s| Fingerprint((*s).to_owned()))
                .collect();
            script.reverse();
            ScriptedEnv {
                binary_present: true,
                script: Mutex::new(script),
                polls: AtomicUsize::new(0),
                deadlines: Mutex::new(Vec::new()),
                spawns: AtomicUsize::new(0),
                spawn_fails: false,
                child_exits: false,
                killed: std::sync::Arc::new(AtomicBool::new(false)),
            }
        }
    }

    struct FlagChild {
        exited: bool,
        killed: std::sync::Arc<AtomicBool>,
    }

    impl TouchChild for FlagChild {
        fn has_exited(&mut self) -> bool {
            self.exited
        }

        fn kill(&mut self) {
            self.killed.store(true, Ordering::SeqCst);
        }
    }

    impl TouchEnvironment for ScriptedEnv {
        fn binary_present(&self) -> bool {
            self.binary_present
        }
        fn fingerprint(&self, deadline: Instant) -> Option<Fingerprint> {
            self.deadlines.lock().unwrap().push(deadline);
            self.polls.fetch_add(1, Ordering::SeqCst);
            let mut script = self.script.lock().unwrap();
            if script.len() > 1 {
                script.pop()
            } else {
                script.last().cloned()
            }
        }
        fn spawn(&self, _deadline: Instant) -> Option<Box<dyn TouchChild>> {
            self.spawns.fetch_add(1, Ordering::SeqCst);
            if self.spawn_fails {
                None
            } else {
                Some(Box::new(FlagChild {
                    exited: self.child_exits,
                    killed: std::sync::Arc::clone(&self.killed),
                }))
            }
        }
        fn sleep(&self, _interval: Duration) {}
    }

    #[test]
    fn gated_attempts_do_not_probe_metadata_and_all_polls_share_one_deadline() {
        let gate = TouchGate::new();
        let env = ScriptedEnv::new(&["a"]);
        assert!(gate.reserve(TOUCH_COOLDOWN, Some(&Fingerprint("cached-login".into()))));
        assert_eq!(touch(&env, &gate, REQUEST), TouchOutcome::Skipped);
        assert_eq!(env.polls.load(Ordering::SeqCst), 0);
        gate.finish();
        assert_eq!(touch(&env, &gate, REQUEST), TouchOutcome::Skipped);
        assert_eq!(env.polls.load(Ordering::SeqCst), 0);
        gate.open_cooldown_for_test();
        assert_eq!(touch(&env, &gate, REQUEST), TouchOutcome::NotRefreshed);
        let deadlines = env.deadlines.lock().unwrap();
        assert!(deadlines.len() > 1);
        assert!(deadlines.iter().all(|deadline| *deadline == deadlines[0]));
    }

    #[test]
    fn the_poll_floor_and_cap_are_bounded_by_the_verification_deadline() {
        assert!(POLL_INTERVAL >= Duration::from_millis(500));
        assert!(POLL_INTERVAL * MAX_POLLS <= MAX_VERIFY_DURATION);
        assert_eq!(MAX_VERIFY_DURATION, Duration::from_secs(15));
    }

    #[test]
    fn verification_stops_when_its_wall_clock_deadline_expires() {
        let env = ScriptedEnv::new(&["before"]);
        let deadline = Instant::now();
        let mut child = env.spawn(deadline).unwrap();
        assert_eq!(
            verify(
                &env,
                child.as_mut(),
                &Fingerprint("before".into()),
                deadline
            ),
            TouchOutcome::NotRefreshed
        );
        assert_eq!(env.polls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_settled_change_is_not_the_first_change() {
        // The carrier moves twice — `b`, then `c` — before settling. The
        // touch must report `c`, never the first change `b`.
        let env = ScriptedEnv::new(&["a", "b", "c"]);
        let outcome = touch(&env, &TouchGate::new(), REQUEST);
        assert_eq!(outcome, TouchOutcome::Settled(Fingerprint("c".into())));
        assert_eq!(env.spawns.load(Ordering::SeqCst), 1);
        assert!(env.killed.load(Ordering::SeqCst));
        // One pre-spawn read, then at least the change plus its stability
        // confirmations.
        assert!(env.polls.load(Ordering::SeqCst) as u32 >= 2 + STABLE_POLLS);
    }

    #[test]
    fn a_change_that_reverts_never_settles() {
        // The carrier flaps back to its pre-spawn state and stays there:
        // whatever wrote it did not leave a new credential behind.
        let env = ScriptedEnv::new(&["a", "b", "a"]);
        assert_eq!(
            touch(&env, &TouchGate::new(), REQUEST),
            TouchOutcome::NotRefreshed
        );
        assert!(env.killed.load(Ordering::SeqCst));
    }

    #[test]
    fn a_carrier_that_never_changes_times_out_at_the_poll_cap() {
        let env = ScriptedEnv::new(&["a"]);
        assert_eq!(
            touch(&env, &TouchGate::new(), REQUEST),
            TouchOutcome::NotRefreshed
        );
        // One pre-spawn read plus exactly `MAX_POLLS` verification polls —
        // the hard cap that keeps macOS polling from becoming a subprocess
        // storm.
        assert_eq!(env.polls.load(Ordering::SeqCst) as u32, 1 + MAX_POLLS);
        assert!(env.killed.load(Ordering::SeqCst));
    }

    #[test]
    fn an_absent_binary_skips_the_touch_entirely() {
        let mut env = ScriptedEnv::new(&["a", "b"]);
        env.binary_present = false;
        assert_eq!(
            touch(&env, &TouchGate::new(), REQUEST),
            TouchOutcome::CliMissing
        );
        assert_eq!(env.spawns.load(Ordering::SeqCst), 0);
        assert_eq!(env.polls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn an_unobservable_carrier_skips_the_touch() {
        struct Blind;
        impl TouchEnvironment for Blind {
            fn binary_present(&self) -> bool {
                true
            }
            fn fingerprint(&self, _deadline: Instant) -> Option<Fingerprint> {
                None
            }
            fn spawn(&self, _deadline: Instant) -> Option<Box<dyn TouchChild>> {
                panic!("an unverifiable refresh must not be started");
            }
            fn sleep(&self, _interval: Duration) {}
        }
        assert_eq!(
            touch(&Blind, &TouchGate::new(), REQUEST),
            TouchOutcome::Skipped
        );
    }

    #[test]
    fn a_failed_spawn_releases_the_gate_but_keeps_the_cooldown() {
        let mut env = ScriptedEnv::new(&["a"]);
        env.spawn_fails = true;
        let gate = TouchGate::new();
        assert_eq!(touch(&env, &gate, REQUEST), TouchOutcome::Skipped);
        // The attempt stamp holds: a second immediate touch is on cooldown.
        assert!(!gate.begin(&Fingerprint("a".into()), TOUCH_COOLDOWN));
        gate.open_cooldown_for_test();
        // Not in-flight: with the cooldown opened, an attempt may start.
        assert!(gate.begin(&Fingerprint("a".into()), TOUCH_COOLDOWN));
    }

    #[test]
    fn early_child_exit_without_a_credential_change_skips_verification() {
        let mut env = ScriptedEnv::new(&["before"]);
        env.child_exits = true;
        assert_eq!(
            touch(&env, &TouchGate::new(), REQUEST),
            TouchOutcome::Skipped
        );
        assert_eq!(env.polls.load(Ordering::SeqCst), 2);
        assert!(env.killed.load(Ordering::SeqCst));
    }

    #[test]
    fn a_credential_written_before_child_exit_can_settle() {
        let mut env = ScriptedEnv::new(&["before", "after"]);
        env.child_exits = true;
        assert_eq!(
            touch(&env, &TouchGate::new(), REQUEST),
            TouchOutcome::Settled(Fingerprint("after".into()))
        );
        assert_eq!(env.polls.load(Ordering::SeqCst), 2 + STABLE_POLLS as usize);
    }

    #[test]
    fn an_unreadable_carrier_does_not_end_verification_after_child_exit() {
        let unreadable = format!("keychain:absent;{}", Fingerprint::UNREADABLE_FILE);
        let mut env = ScriptedEnv::new(&[&unreadable, &unreadable, "after"]);
        env.child_exits = true;
        assert_eq!(
            touch(&env, &TouchGate::new(), REQUEST),
            TouchOutcome::Settled(Fingerprint("after".into()))
        );
    }

    #[test]
    fn the_gate_dedups_in_flight_attempts_and_cools_down_between_them() {
        let gate = TouchGate::new();
        let fingerprint = Fingerprint("a".into());
        assert!(gate.begin(&fingerprint, TOUCH_COOLDOWN));
        // In flight: no second attempt.
        assert!(!gate.begin(&fingerprint, TOUCH_COOLDOWN));
        gate.finish();
        // Finished, but inside `TOUCH_COOLDOWN`: still no second attempt.
        assert!(!gate.begin(&fingerprint, TOUCH_COOLDOWN));
        gate.open_cooldown_for_test();
        assert!(gate.begin(&fingerprint, TOUCH_COOLDOWN));
    }

    #[test]
    fn a_terminal_failure_blocks_until_the_credential_material_changes() {
        let gate = TouchGate::new();
        gate.mark_terminal(Fingerprint("dead".into()));
        gate.open_cooldown_for_test();
        // The carrier still matches the terminal fingerprint: waiting will
        // not fix `invalid_grant`, so no touch runs.
        assert!(!gate.begin(&Fingerprint("dead".into()), TOUCH_COOLDOWN));
        let env = ScriptedEnv::new(&["dead", "fresh"]);
        assert_eq!(touch(&env, &gate, REQUEST), TouchOutcome::Terminal);
        assert_eq!(env.spawns.load(Ordering::SeqCst), 0);
        // New material lifts the terminal block after the probe cooldown.
        gate.open_cooldown_for_test();
        assert!(gate.begin(&Fingerprint("fresh".into()), TOUCH_COOLDOWN));
    }

    #[test]
    fn clearing_the_terminal_state_reopens_the_original_fingerprint() {
        let gate = TouchGate::new();
        gate.mark_terminal(Fingerprint("dead".into()));
        gate.clear_terminal();
        gate.open_cooldown_for_test();
        assert!(gate.begin(&Fingerprint("dead".into()), TOUCH_COOLDOWN));
    }

    #[test]
    fn a_background_attempt_waits_longer_than_a_user_attempt() {
        assert!(BACKGROUND_TOUCH_COOLDOWN > TOUCH_COOLDOWN);
        let gate = TouchGate::new();
        let fingerprint = Fingerprint("a".into());
        assert!(gate.begin(&fingerprint, BACKGROUND_TOUCH_COOLDOWN));
        gate.finish();
        assert!(!gate.begin(&fingerprint, BACKGROUND_TOUCH_COOLDOWN));
        // A zero cooldown shows that the stamp alone decides.
        assert!(gate.begin(&fingerprint, Duration::ZERO));
    }

    #[test]
    fn a_single_attempt_that_does_not_settle_remains_recoverable() {
        let request = REQUEST;
        let gate = TouchGate::new();
        let env = ScriptedEnv::new(&["blank"]);
        assert_eq!(touch(&env, &gate, request), TouchOutcome::NotRefreshed);
        gate.open_cooldown_for_test();
        let again = ScriptedEnv::new(&["blank"]);
        assert_eq!(touch(&again, &gate, request), TouchOutcome::NotRefreshed);
        assert_eq!(again.spawns.load(Ordering::SeqCst), 1);
        // A refresh before expiry keeps trying after a timeout.
        let gate = TouchGate::new();
        assert_eq!(
            touch(&ScriptedEnv::new(&["a"]), &gate, REQUEST),
            TouchOutcome::NotRefreshed
        );
        gate.open_cooldown_for_test();
        assert!(gate.begin(&Fingerprint("a".into()), TOUCH_COOLDOWN));
    }

    #[test]
    fn repeated_offline_attempts_do_not_require_sign_in() {
        let request = REQUEST;
        let gate = TouchGate::new();
        for _ in 0..5 {
            assert_eq!(
                touch(&ScriptedEnv::new(&["dead"]), &gate, request),
                TouchOutcome::NotRefreshed
            );
            gate.open_cooldown_for_test();
        }
        assert_eq!(
            touch(&ScriptedEnv::new(&["dead"]), &gate, request),
            TouchOutcome::NotRefreshed
        );
        gate.open_cooldown_for_test();
        let blocked = ScriptedEnv::new(&["dead"]);
        assert_eq!(touch(&blocked, &gate, request), TouchOutcome::NotRefreshed);
        assert_eq!(blocked.spawns.load(Ordering::SeqCst), 1);
        assert!(!gate.is_terminal_for_test());
        gate.open_cooldown_for_test();
        assert_eq!(
            touch(&ScriptedEnv::new(&["new"]), &gate, request),
            TouchOutcome::NotRefreshed
        );
    }

    #[test]
    fn a_working_login_keeps_later_attempts_recoverable() {
        let request = REQUEST;
        let gate = TouchGate::new();
        assert_eq!(
            touch(&ScriptedEnv::new(&["a"]), &gate, request),
            TouchOutcome::NotRefreshed
        );
        gate.clear_terminal();
        gate.open_cooldown_for_test();
        assert_eq!(
            touch(&ScriptedEnv::new(&["a"]), &gate, request),
            TouchOutcome::NotRefreshed
        );
    }

    #[test]
    fn a_failed_read_is_retried_three_times_with_backoff() {
        let waits = Mutex::new(Vec::new());
        let sleep = |delay: Duration| waits.lock().unwrap().push(delay);
        let calls = AtomicUsize::new(0);
        let result: Result<(), u32> = with_retries(&sleep, || {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        });
        assert_eq!(result, Err(4));
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert_eq!(*waits.lock().unwrap(), RETRY_DELAYS.to_vec());

        let waits = Mutex::new(Vec::new());
        let sleep = |delay: Duration| waits.lock().unwrap().push(delay);
        let calls = AtomicUsize::new(0);
        let result = with_retries(&sleep, || {
            (calls.fetch_add(1, Ordering::SeqCst) == 1).then_some("found")
        });
        assert_eq!(result, Ok("found"));
        assert_eq!(*waits.lock().unwrap(), vec![RETRY_DELAYS[0]]);
    }

    #[test]
    fn an_expired_deadline_prevents_another_retry() {
        let calls = AtomicUsize::new(0);
        let result = with_retries_until(Instant::now(), &|_| {}, || {
            calls.fetch_add(1, Ordering::SeqCst);
            None::<()>
        });
        assert_eq!(result, Err(0));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn retry_backoff_uses_only_the_remaining_deadline() {
        let calls = AtomicUsize::new(0);
        let deadline = Instant::now() + Duration::from_millis(20);
        let result = with_retries_until(deadline, &std::thread::sleep, || {
            calls.fetch_add(1, Ordering::SeqCst);
            None::<()>
        });
        assert_eq!(result, Err(1));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_absent_item_is_an_answer_and_is_not_retried() {
        let calls = AtomicUsize::new(0);
        let result = retry_metadata(&|_| {}, || {
            calls.fetch_add(1, Ordering::SeqCst);
            KeychainMetadata::Absent
        });
        assert!(matches!(result, Ok(KeychainMetadata::Absent)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let result = retry_metadata(&|_| {}, || KeychainMetadata::Unreadable);
        assert!(matches!(result, Err(4)));
    }
}
