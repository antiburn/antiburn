//! Scoped passes: the narrow work a watcher burst can answer without a full
//! discovery walk.
//!
//! [`classify_burst`] routes session, title-store, agent, and database changes.
//! [`Floors`] limits each lane and keeps deferred work.
//! The refresh functions run admitted work without overlap.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use antiburn_local::discovery::{Explorers, SessionLog, SessionSource, WatchRoot};
use antiburn_local::model::AgentKind;
use antiburn_local::platform::environment::DiscoveryEnvironment;
use tauri::{AppHandle, Manager};
use tokio::time::Instant;

use crate::store::{SessionActivityKey, SessionRecord, Store};

use super::ScanController;

/// T2: a refreshed session is not refreshed again before this interval ends.
pub const TARGETED_MIN_INTERVAL: Duration = Duration::from_secs(10);

/// T4: an agent's rediscovery runs at most this often.
pub const AGENT_REDISCOVER_MIN_INTERVAL: Duration = Duration::from_secs(20);

/// T5: a database-backed agent's rediscovery runs at most this often — longer
/// than [`AGENT_REDISCOVER_MIN_INTERVAL`] because every write under such an
/// agent's root looks like a new session to the classifier.
pub const DB_AGENT_REDISCOVER_MIN_INTERVAL: Duration = Duration::from_secs(30);

pub(super) const OPENCODE_DB_AGENT_REDISCOVER_MIN_INTERVAL: Duration = Duration::from_secs(2);

/// An indexed-title refresh runs at most this often for each agent.
pub const TITLE_REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(10);

/// T7: how long the scheduler waits before retrying admitted work that found
/// a command's pass already holding the running flag.
pub const SCOPED_RETRY: Duration = Duration::from_millis(500);

/// File name suffixes the classifier treats as a database-backed agent's
/// store (T5): the vendor extensions themselves, plus their SQLite WAL and
/// rollback-journal sidecars.
const DATABASE_EXTENSIONS: [&str; 4] = ["vscdb", "db", "sqlite", "sqlite3"];
const DATABASE_SIDECAR_SUFFIXES: [&str; 2] = ["-wal", "-journal"];

/// How many of a burst's paths the classification log line shows.
const LOG_PATH_SAMPLE: usize = 8;

/// What one path in a burst means for the scheduler.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ClassifiedPath {
    Sessions(BTreeSet<SessionActivityKey>),
    IndexedTitles(AgentKind),
    DatabaseAgent(AgentKind),
    Agent(AgentKind),
    /// A path the agent's explorer calls quiet: rediscover, but not activity.
    QuietAgent(AgentKind),
    Ignored,
}

/// A burst's classifications, folded together. Sets rather than counts: the
/// scheduler merges bursts across wakes (T7), and a repeated path or agent
/// must not be double-counted or double-admitted.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ScopedWork {
    pub sessions: BTreeSet<SessionActivityKey>,
    pub title_agents: BTreeSet<AgentKind>,
    pub agents: BTreeSet<AgentKind>,
    pub db_agents: BTreeSet<AgentKind>,
    /// Agents whose only evidence in the burst is a quiet path. They are
    /// rediscovered on the T3 floor, and the lifecycle bus hears nothing.
    pub quiet_agents: BTreeSet<AgentKind>,
}

/// Native file activity keys grouped by their source label.
pub type ActivityKeysBySourceLabel = HashMap<String, BTreeSet<SessionActivityKey>>;

/// Resolves one batch of candidate source labels.
pub type SourceLabelLookup<'a> = dyn Fn(&BTreeSet<String>) -> ActivityKeysBySourceLabel + 'a;

#[cfg(test)]
pub fn has_opencode_database_change(paths: &[PathBuf]) -> bool {
    paths.iter().any(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| matches!(name, "opencode.db" | "opencode.db-wal"))
    })
}

impl ScopedWork {
    pub(super) fn remove_opencode(&mut self) -> bool {
        let agent = AgentKind::OpenCode;
        let plain = self.agents.remove(&agent);
        let quiet = self.quiet_agents.remove(&agent);
        self.db_agents.remove(&agent) || plain || quiet
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
            && self.title_agents.is_empty()
            && self.agents.is_empty()
            && self.db_agents.is_empty()
            && self.quiet_agents.is_empty()
    }

    /// Fold another burst's work in, dropping nothing (T7).
    pub fn merge(&mut self, other: ScopedWork) {
        self.sessions.extend(other.sessions);
        self.title_agents.extend(other.title_agents);
        self.agents.extend(other.agents);
        self.db_agents.extend(other.db_agents);
        self.quiet_agents.extend(other.quiet_agents);
    }

    /// Drop newer requests for work a retry is about to read again.
    pub(super) fn remove_matching(&mut self, retry: &Self) {
        self.sessions.retain(|key| !retry.sessions.contains(key));
        self.title_agents
            .retain(|agent| !retry.title_agents.contains(agent));
        let needs_discovery = |agent: &AgentKind| {
            !retry.agents.contains(agent)
                && !retry.db_agents.contains(agent)
                && !retry.quiet_agents.contains(agent)
        };
        self.agents.retain(needs_discovery);
        self.db_agents.retain(needs_discovery);
        self.quiet_agents.retain(needs_discovery);
    }
}

/// Classify every path in a burst against `home` and `lookup`, and fold the
/// result into one [`ScopedWork`]. The lookup runs once with every distinct
/// direct and ancestor candidate from the burst.
///
/// The store's indexed native file lookup backs `lookup` in production.
pub fn classify_burst(
    paths: &[PathBuf],
    home: &Path,
    lookup: &SourceLabelLookup<'_>,
) -> ScopedWork {
    let roots = all_agent_roots(home);
    let candidates = paths
        .iter()
        .flat_map(|path| source_label_candidates(path, &roots))
        .collect::<BTreeSet<_>>();
    let matches = lookup(&candidates);
    let mut work = ScopedWork::default();
    let mut ignored = 0usize;
    for path in paths {
        match classify_path(path, home, &roots, &matches) {
            ClassifiedPath::Sessions(keys) => {
                work.sessions.extend(keys);
            }
            ClassifiedPath::IndexedTitles(agent) => {
                work.title_agents.insert(agent);
            }
            ClassifiedPath::DatabaseAgent(agent) => {
                work.db_agents.insert(agent);
            }
            ClassifiedPath::Agent(agent) => {
                work.agents.insert(agent);
            }
            ClassifiedPath::QuietAgent(agent) => {
                work.quiet_agents.insert(agent);
            }
            ClassifiedPath::Ignored => ignored += 1,
        }
    }
    // An agent already admitted on its own file evidence needs no separate
    // database-triggered rediscovery: both lead to the same
    // `discover_recent` call, and the shorter T3 floor already covers it.
    work.db_agents.retain(|agent| !work.agents.contains(agent));
    // A quiet path adds nothing to an agent the burst already rediscovers.
    work.quiet_agents
        .retain(|agent| !work.agents.contains(agent) && !work.db_agents.contains(agent));
    work.title_agents
        .retain(|agent| !work.agents.contains(agent) && !work.db_agents.contains(agent));
    let sample = paths
        .iter()
        .take(LOG_PATH_SAMPLE)
        .map(|path| path.to_string_lossy())
        .collect::<Vec<_>>()
        .join(",");
    ::tracing::debug!(
        event = "scan_burst_classified",
        sessions = work.sessions.len(),
        title_agents = work.title_agents.len(),
        agents = work.agents.len(),
        db_agents = work.db_agents.len(),
        quiet_agents = work.quiet_agents.len(),
        ignored,
        paths = %sample,
        path_count = paths.len(),
    );
    work
}

/// Classify a watcher burst without running its root checks or SQLite lookup
/// on an async worker.
pub(super) async fn classify_store_burst(
    store: &crate::store::Store,
    home: PathBuf,
    paths: Vec<PathBuf>,
) -> anyhow::Result<ScopedWork> {
    super::store_task(store, move |store| {
        Ok(classify_burst(&paths, &home, &|labels| {
            store
                .native_file_session_activity_keys(labels)
                .unwrap_or_default()
        }))
    })
    .await
}

fn classify_path(
    path: &Path,
    home: &Path,
    roots: &[(AgentKind, WatchRoot)],
    matches: &HashMap<String, BTreeSet<SessionActivityKey>>,
) -> ClassifiedPath {
    for source_label in source_label_candidates(path, roots) {
        if let Some(keys) = matches.get(&source_label) {
            return ClassifiedPath::Sessions(keys.clone());
        }
    }
    if let Some(agent) = indexed_title_store_owner(path, home) {
        return ClassifiedPath::IndexedTitles(agent);
    }
    if is_database_path(path)
        && let Some(agent) = owning_agent(path, roots)
    {
        return ClassifiedPath::DatabaseAgent(agent);
    }
    match owning_agent(path, roots) {
        Some(agent) if Explorers::DISK.is_quiet_path_for(&agent, path, home) => {
            ClassifiedPath::QuietAgent(agent)
        }
        Some(agent) => ClassifiedPath::Agent(agent),
        None => ClassifiedPath::Ignored,
    }
}

fn source_label_candidates(path: &Path, roots: &[(AgentKind, WatchRoot)]) -> Vec<String> {
    let mut candidates = vec![path.to_string_lossy().into_owned()];
    let mut current = path.parent();
    while let Some(dir) = current {
        if !roots.iter().any(|(_, root)| dir.starts_with(&root.path)) {
            break;
        }
        candidates.push(dir.with_extension("jsonl").to_string_lossy().into_owned());
        current = dir.parent();
    }
    candidates
}

fn indexed_title_store_owner(path: &Path, home: &Path) -> Option<AgentKind> {
    AgentKind::ALL.iter().copied().find(|agent| {
        Explorers::DISK
            .indexed_title_watch_files_for(agent, home)
            .iter()
            .any(|file| path == file || is_sidecar_of(path, file))
    })
}

fn is_sidecar_of(path: &Path, file: &Path) -> bool {
    is_database_path(file)
        && DATABASE_SIDECAR_SUFFIXES.iter().any(|suffix| {
            let mut sidecar = file.as_os_str().to_os_string();
            sidecar.push(suffix);
            path.as_os_str() == sidecar
        })
}

/// T5: whether `path`'s file name is one of the database extensions, or a
/// `-wal` / `-journal` sidecar of one.
fn is_database_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if let Some(extension) = path.extension().and_then(|ext| ext.to_str())
        && DATABASE_EXTENSIONS
            .iter()
            .any(|candidate| extension.eq_ignore_ascii_case(candidate))
    {
        return true;
    }
    DATABASE_SIDECAR_SUFFIXES.iter().any(|suffix| {
        name.strip_suffix(suffix).is_some_and(|stem| {
            Path::new(stem)
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    DATABASE_EXTENSIONS
                        .iter()
                        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
                })
        })
    })
}

/// The agent whose watch root is the longest matching prefix of `path`, or
/// `None` when no watch root claims it.
///
/// T3: watch-root prefix matching, not [`Explorers::infer_agent_and_surface`]
/// — the watch roots are exactly what the watcher registered, so this
/// classification cannot disagree with what was watched.
pub fn owning_agent(path: &Path, roots: &[(AgentKind, WatchRoot)]) -> Option<AgentKind> {
    roots
        .iter()
        .filter(|(_, root)| path.starts_with(&root.path))
        .max_by_key(|(_, root)| root.path.as_os_str().len())
        .map(|(agent, _)| *agent)
}

/// Every agent's watch roots, resolved against `home`, paired with the agent
/// that owns each — the same roots the watcher registered, built fresh per
/// classification since a burst is rare enough that caching is not worth the
/// staleness risk of an agent installed after start-up.
fn all_agent_roots(home: &Path) -> Vec<(AgentKind, WatchRoot)> {
    AgentKind::ALL
        .iter()
        .flat_map(|agent| {
            Explorers::DISK
                .watch_roots_for(agent, home)
                .into_iter()
                .map(move |root| (*agent, root))
        })
        .collect()
}

/// Read new native JSONL transcripts without waiting for agent discovery.
/// Pi and Codex use the agent probe so their layout and state checks run first.
pub(super) fn direct_live_logs(
    paths: &[PathBuf],
    home: &Path,
    known: &BTreeSet<SessionActivityKey>,
) -> Vec<SessionLog> {
    let roots = all_agent_roots(home);
    paths
        .iter()
        .filter_map(|path| {
            if source_label_candidates(path, &roots)
                .iter()
                .any(|label| known.iter().any(|key| &key.source_label == label))
            {
                return None;
            }
            if path
                .extension()
                .is_none_or(|extension| extension != "jsonl")
            {
                return None;
            }
            let agent = owning_agent(path, &roots)?;
            if !matches!(agent, AgentKind::Claude | AgentKind::OpenCode) {
                return None;
            }
            live_file_log(agent, path.clone())
        })
        .collect()
}

/// Stat one allowed, regular source file on a blocking thread. Its current
/// modification time bounds activity when the transcript has no usable time.
pub(super) fn live_file_log(agent: AgentKind, path: PathBuf) -> Option<SessionLog> {
    if (agent == AgentKind::Claude
        && antiburn_local::discovery::agents::claude::is_audit_log(&path))
        || !super::watch::source_path_allowed(&path)
    {
        return None;
    }
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let updated_at = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(SessionLog {
        agent_type: agent,
        source: SessionSource::File(path),
        updated_at: Some(i64::try_from(updated_at.as_secs()).ok()?),
        environment: DiscoveryEnvironment::Native,
    })
}

/// Tracks the last admitted run per session and per agent, so the scheduler
/// can enforce T2, T4, and T5's floors without dropping the work a floor
/// defers (T7).
#[derive(Debug, Default)]
pub struct Floors {
    sessions: HashMap<SessionActivityKey, Instant>,
    titles: HashMap<AgentKind, Instant>,
    agents: HashMap<AgentKind, Instant>,
}

impl Floors {
    /// Split `work` into the part whose floor has elapsed (admitted, and
    /// stamped here as run at `now`) and the part still inside its floor
    /// (deferred, unstamped). Returns the deferred part's earliest due
    /// instant, for the scheduler's sleep arm.
    pub fn admit(
        &mut self,
        work: ScopedWork,
        now: Instant,
    ) -> (ScopedWork, ScopedWork, Option<Instant>) {
        let mut run_now = ScopedWork::default();
        let mut deferred = ScopedWork::default();
        let mut earliest_due = None;

        for key in work.sessions {
            let last_run = self.sessions.get(&key).copied();
            let mut outcome = Admission {
                run_now: &mut run_now.sessions,
                deferred: &mut deferred.sessions,
                earliest_due: &mut earliest_due,
            };
            outcome.admit(key, last_run, TARGETED_MIN_INTERVAL, now);
        }
        for agent in work.title_agents {
            let last_run = self.titles.get(&agent).copied();
            let mut outcome = Admission {
                run_now: &mut run_now.title_agents,
                deferred: &mut deferred.title_agents,
                earliest_due: &mut earliest_due,
            };
            outcome.admit(agent, last_run, TITLE_REFRESH_MIN_INTERVAL, now);
        }
        for agent in work.agents {
            let last_run = self.agents.get(&agent).copied();
            let mut outcome = Admission {
                run_now: &mut run_now.agents,
                deferred: &mut deferred.agents,
                earliest_due: &mut earliest_due,
            };
            outcome.admit(agent, last_run, AGENT_REDISCOVER_MIN_INTERVAL, now);
        }
        for agent in work.db_agents {
            let last_run = self.agents.get(&agent).copied();
            let min_interval = if agent == AgentKind::OpenCode {
                OPENCODE_DB_AGENT_REDISCOVER_MIN_INTERVAL
            } else {
                DB_AGENT_REDISCOVER_MIN_INTERVAL
            };
            let mut outcome = Admission {
                run_now: &mut run_now.db_agents,
                deferred: &mut deferred.db_agents,
                earliest_due: &mut earliest_due,
            };
            outcome.admit(agent, last_run, min_interval, now);
        }
        for agent in work.quiet_agents {
            let last_run = self.agents.get(&agent).copied();
            let mut outcome = Admission {
                run_now: &mut run_now.quiet_agents,
                deferred: &mut deferred.quiet_agents,
                earliest_due: &mut earliest_due,
            };
            outcome.admit(agent, last_run, AGENT_REDISCOVER_MIN_INTERVAL, now);
        }

        self.stamp(&run_now, now);
        (run_now, deferred, earliest_due)
    }

    /// Settle agent discovery. A full pass only scans its own window, so
    /// exact-session and title work still need their own reads. The OpenCode
    /// history slice can miss the changed row, so retain its live probe.
    pub(super) fn settle_full_pass(&mut self, work: &mut ScopedWork, now: Instant) {
        let probe = work.remove_opencode();
        self.stamp(
            &ScopedWork {
                agents: std::mem::take(&mut work.agents),
                db_agents: std::mem::take(&mut work.db_agents),
                quiet_agents: std::mem::take(&mut work.quiet_agents),
                ..ScopedWork::default()
            },
            now,
        );
        if probe {
            work.db_agents.insert(AgentKind::OpenCode);
        }
    }

    /// Stamp every item in `work` as run at `now`, without deciding anything.
    pub fn stamp(&mut self, work: &ScopedWork, now: Instant) {
        for key in &work.sessions {
            self.sessions.insert(key.clone(), now);
        }
        for agent in &work.title_agents {
            self.titles.insert(*agent, now);
        }
        for agent in work
            .agents
            .iter()
            .chain(work.db_agents.iter())
            .chain(work.quiet_agents.iter())
        {
            self.agents.insert(*agent, now);
        }
    }
}

/// One floor's decision output, bundled so [`Floors::admit`] can hand it to
/// [`Admission::admit`] as a single argument per item kind.
struct Admission<'a, K: Ord> {
    run_now: &'a mut BTreeSet<K>,
    deferred: &'a mut BTreeSet<K>,
    earliest_due: &'a mut Option<Instant>,
}

impl<K: Ord> Admission<'_, K> {
    /// Admit `item` now when its floor has elapsed since `last_run`, or
    /// defer it and widen `earliest_due` to cover when it will.
    fn admit(&mut self, item: K, last_run: Option<Instant>, floor: Duration, now: Instant) {
        match last_run.map(|last| last + floor) {
            Some(due) if due > now => {
                self.deferred.insert(item);
                *self.earliest_due =
                    Some(self.earliest_due.map_or(due, |current| current.min(due)));
            }
            _ => {
                self.run_now.insert(item);
            }
        }
    }
}

/// What one targeted or agent-scoped pass persisted, for the caller's log
/// line.
pub struct ScopedSummary {
    pub sessions: usize,
    pub re_described: usize,
}

/// T1: refresh exactly the sessions named in `keys`, without discovery,
/// without touching repositories or per-agent scan bookkeeping, and without
/// the `scan:started` / `scan:finished` events a full or agent-scoped pass
/// emits.
///
/// Return `Ok(None)` if another scan owns the slot or Stop interrupts the write.
/// The caller keeps the keys pending for the next background attempt.
pub(super) async fn refresh_sessions(
    app: &AppHandle,
    keys: &BTreeSet<SessionActivityKey>,
) -> anyhow::Result<Option<ScopedSummary>> {
    if keys.is_empty() {
        return Ok(Some(ScopedSummary {
            sessions: 0,
            re_described: 0,
        }));
    }
    let controller = app.state::<ScanController>();
    if !super::on_demand_start(&controller) {
        return Ok(None);
    }
    let started_at = std::time::Instant::now();
    let mut ownership = super::ScanOwnership::new(app.state::<ScanController>());
    let outcome = refresh_sessions_locked(app, keys).await;
    let cancelled = controller.cancelled();
    ownership.release();
    let Some(summary) = completed_refresh(outcome, cancelled)? else {
        return Ok(None);
    };
    ::tracing::debug!(
        event = "scan_targeted_finished",
        sessions = summary.sessions,
        re_described = summary.re_described,
        duration_ms = started_at.elapsed().as_millis() as u64,
    );
    Ok(Some(summary))
}

/// Refresh durable titles without discovery or transcript reads.
pub(super) async fn refresh_indexed_titles(
    app: &AppHandle,
    agents: &BTreeSet<AgentKind>,
) -> anyhow::Result<Option<ScopedSummary>> {
    if agents.is_empty() {
        return Ok(Some(ScopedSummary {
            sessions: 0,
            re_described: 0,
        }));
    }
    let controller = app.state::<ScanController>();
    if !super::on_demand_start(&controller) {
        return Ok(None);
    }
    let started_at = std::time::Instant::now();
    let mut ownership = super::ScanOwnership::new(app.state::<ScanController>());
    let outcome = super::owner::refresh_titles(app, agents).await;
    let cancelled = controller.cancelled();
    ownership.release();
    let Some(summary) = completed_refresh(outcome, cancelled)? else {
        return Ok(None);
    };
    ::tracing::debug!(
        event = "scan_titles_finished",
        agents = agents.len(),
        sessions = summary.sessions,
        changed = summary.re_described,
        duration_ms = started_at.elapsed().as_millis() as u64,
    );
    Ok(Some(summary))
}

/// Keep stopped work queued. Preserve a lock error so the scheduler waits
/// before it retries that work.
fn completed_refresh(
    outcome: anyhow::Result<ScopedSummary>,
    cancelled: bool,
) -> anyhow::Result<Option<ScopedSummary>> {
    match outcome {
        Err(error) if super::sqlite_contention(&error).is_some() => Err(error),
        _ if cancelled => Ok(None),
        result => result.map(Some),
    }
}

async fn refresh_sessions_locked(
    app: &AppHandle,
    keys: &BTreeSet<SessionActivityKey>,
) -> anyhow::Result<ScopedSummary> {
    let store = app.state::<Store>();
    let keys = keys.clone();
    let (write_fence, previous_records, logs) = super::store_retry::blocking(
        &store,
        "targeted_sessions",
        || app.state::<ScanController>().cancelled(),
        move |store| targeted_sessions(&store, &keys),
    )
    .await?;
    let mut incremental = super::IncrementalAdmission {
        io: super::AdmissionIo::for_scan(app),
        store: &store,
        previous_records,
        evidence_agents: Vec::new(),
        write_fence,
        error: None,
        outcomes: HashMap::new(),
        list_changed: false,
        #[cfg(feature = "cloud")]
        folder_counts_dirty: false,
    };
    let described = super::owner::refresh_logs(app, logs, &mut incremental).await?;
    incremental.finish()?;

    Ok(ScopedSummary {
        sessions: described.records.len(),
        re_described: described.changed.len(),
    })
}

/// Capture the write fence before preparing the native file candidates.
fn targeted_sessions(
    store: &crate::store::Store,
    keys: &BTreeSet<SessionActivityKey>,
) -> anyhow::Result<(
    u64,
    HashMap<super::SessionKey, SessionRecord>,
    Vec<SessionLog>,
)> {
    let write_fence = store.capture_destructive_write_epoch();

    let mut previous_records = HashMap::new();
    let mut logs = Vec::new();
    for key in keys {
        let Some(record) = store.session_record_by_activity_key(key)? else {
            continue;
        };
        // Only a native file source can be reused this way; a provider-database
        // or inline session has no path to re-describe from.
        if record.source_kind != "file" || record.key.environment_key != "native" {
            continue;
        }
        let Some(agent) = AgentKind::from_slug(&record.key.agent) else {
            continue;
        };
        let path = PathBuf::from(&record.source_label);
        let Some(log) = live_file_log(agent, path) else {
            // The tick's full pass evicts a session whose source vanished;
            // a targeted refresh only skips it.
            ::tracing::debug!(event = "scan_targeted_source_missing", source_label = %record.source_label);
            continue;
        };
        logs.push(log);
        previous_records.insert(record.key.clone(), record);
    }
    Ok((write_fence, previous_records, logs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(path: &str, recursive: bool) -> WatchRoot {
        let path = PathBuf::from(path);
        if recursive {
            WatchRoot::recursive(path)
        } else {
            WatchRoot::shallow(path)
        }
    }

    fn key(source_label: &str) -> SessionActivityKey {
        SessionActivityKey::new("native", "claude-code", source_label)
    }

    #[test]
    fn opencode_database_watcher_paths_are_recognized() {
        assert!(has_opencode_database_change(&[PathBuf::from(
            "/home/user/.local/share/opencode/opencode.db-wal"
        ),]));
        assert!(!has_opencode_database_change(&[PathBuf::from(
            "/home/user/.local/share/opencode/storage/session.json"
        ),]));
    }

    #[test]
    fn a_full_pass_keeps_queued_exact_session_and_title_work() {
        let mut floors = Floors::default();
        let exact_session = key("/synthetic/session.jsonl");
        let mut work = ScopedWork {
            sessions: BTreeSet::from([exact_session.clone()]),
            title_agents: BTreeSet::from([AgentKind::Claude]),
            db_agents: BTreeSet::from([AgentKind::OpenCode]),
            ..ScopedWork::default()
        };
        floors.settle_full_pass(&mut work, Instant::now());

        assert_eq!(work.db_agents, BTreeSet::from([AgentKind::OpenCode]));
        assert_eq!(work.sessions, BTreeSet::from([exact_session]));
        assert_eq!(work.title_agents, BTreeSet::from([AgentKind::Claude]));
    }

    #[test]
    fn a_stopped_refresh_does_not_acknowledge_its_work() {
        let partial = ScopedSummary {
            sessions: 1,
            re_described: 1,
        };
        assert!(completed_refresh(Ok(partial), true).unwrap().is_none());

        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            None,
        );
        assert!(matches!(
            completed_refresh(Err(busy.into()), true),
            Err(error) if super::super::sqlite_contention(&error).is_some()
        ));
    }

    #[test]
    fn new_pi_and_codex_paths_require_the_agent_probe() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let paths = [
            home.join(".pi/agent/sessions/project/a.jsonl"),
            home.join(".pi/agent/sessions/project/deep/b.jsonl"),
            home.join(".codex/sessions/2026/01/01/rollout-child.jsonl"),
        ];
        for path in &paths {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "{}\n").unwrap();
        }
        let work = classify_burst(&paths, &home, &|_| HashMap::new());
        assert_eq!(
            work.agents,
            BTreeSet::from([AgentKind::Pi, AgentKind::Codex])
        );
        assert!(direct_live_logs(&paths, &home, &work.sessions).is_empty());
    }

    #[test]
    fn direct_source_uses_current_file_modification_time() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let path = home.join(".claude/projects/project/session.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::fs::File::create(&path).unwrap();
        file.set_times(
            std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(42)),
        )
        .unwrap();
        let logs = direct_live_logs(&[path], &home, &BTreeSet::new());
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].updated_at, Some(42));
    }

    #[test]
    fn claude_audit_logs_cannot_enter_through_a_file_hint() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let audit = home.join(".claude/projects/project/Audit1.jsonl");
        std::fs::create_dir_all(audit.parent().unwrap()).unwrap();
        std::fs::write(&audit, "{}\n").unwrap();
        assert!(direct_live_logs(std::slice::from_ref(&audit), &home, &BTreeSet::new()).is_empty());
        assert!(live_file_log(AgentKind::Claude, audit).is_none());
    }

    fn lookup_for(
        key: SessionActivityKey,
    ) -> impl Fn(&BTreeSet<String>) -> HashMap<String, BTreeSet<SessionActivityKey>> {
        move |source_labels| {
            source_labels
                .contains(&key.source_label)
                .then(|| (key.source_label.clone(), BTreeSet::from([key.clone()])))
                .into_iter()
                .collect()
        }
    }

    /// Cursor's real watch root for `home`, so a `classify_burst` test (which
    /// resolves roots through the actual [`Explorers::DISK`] registry, not a
    /// fake) exercises a path the classifier would really see — the root's
    /// shape differs by platform.
    fn cursor_watch_root(home: &Path) -> PathBuf {
        Explorers::DISK
            .watch_roots_for(&AgentKind::Cursor, home)
            .into_iter()
            .next()
            .expect("Cursor has at least one watch root")
            .path
    }

    #[test]
    fn a_path_equal_to_a_stored_source_label_is_a_known_session() {
        let home = PathBuf::from("/home/avery");
        let session_path = home.join(".claude/projects/demo/abc.jsonl");
        let expected = key(&session_path.to_string_lossy());
        let lookup = lookup_for(expected.clone());

        let work = classify_burst(&[session_path], &home, &lookup);
        assert_eq!(work.sessions, BTreeSet::from([expected]));
        assert!(work.agents.is_empty());
        assert!(work.db_agents.is_empty());
    }

    #[test]
    fn a_subagent_transcript_resolves_to_its_parent_sessions_jsonl_sibling() {
        let home = PathBuf::from("/home/avery");
        let parent = home.join(".claude/projects/demo/abc.jsonl");
        let subagent = home.join(".claude/projects/demo/abc/subagents/agent-1.jsonl");
        let expected = key(&parent.to_string_lossy());
        let lookup = lookup_for(expected.clone());

        let work = classify_burst(&[subagent], &home, &lookup);
        assert_eq!(work.sessions, BTreeSet::from([expected]));
    }

    #[test]
    fn the_nearest_matching_ancestor_keeps_lookup_precedence() {
        let home = PathBuf::from("/home/avery");
        let nearest = home.join(".claude/projects/demo/abc/subagents.jsonl");
        let parent = home.join(".claude/projects/demo/abc.jsonl");
        let changed = home.join(".claude/projects/demo/abc/subagents/agent-1/data.jsonl");
        let nearest_key = key(&nearest.to_string_lossy());
        let parent_key = key(&parent.to_string_lossy());
        let lookup = move |source_labels: &BTreeSet<String>| {
            [nearest_key.clone(), parent_key.clone()]
                .into_iter()
                .filter(|key| source_labels.contains(&key.source_label))
                .map(|key| (key.source_label.clone(), BTreeSet::from([key])))
                .collect()
        };

        let work = classify_burst(&[changed], &home, &lookup);
        assert_eq!(
            work.sessions,
            BTreeSet::from([key(&nearest.to_string_lossy())])
        );
    }

    #[test]
    fn a_direct_match_precedes_an_ancestor_match() {
        let home = PathBuf::from("/home/avery");
        let direct = home.join(".claude/projects/demo/abc/subagents/agent-1.jsonl");
        let parent = home.join(".claude/projects/demo/abc.jsonl");
        let direct_key = key(&direct.to_string_lossy());
        let parent_key = key(&parent.to_string_lossy());
        let lookup = move |source_labels: &BTreeSet<String>| {
            [direct_key.clone(), parent_key.clone()]
                .into_iter()
                .filter(|key| source_labels.contains(&key.source_label))
                .map(|key| (key.source_label.clone(), BTreeSet::from([key])))
                .collect()
        };

        let work = classify_burst(std::slice::from_ref(&direct), &home, &lookup);
        assert_eq!(
            work.sessions,
            BTreeSet::from([key(&direct.to_string_lossy())])
        );
    }

    #[test]
    fn duplicate_deep_paths_use_one_deduplicated_batch_lookup() {
        let home = PathBuf::from("/home/avery");
        let roots = all_agent_roots(&home);
        let mut changed = home.join(".claude/projects/demo/session/subagents");
        for depth in 0..40 {
            changed.push(format!("level-{depth}"));
        }
        changed.push("agent-1.jsonl");
        let expected = source_label_candidates(&changed, &roots)
            .into_iter()
            .collect::<BTreeSet<_>>();
        let paths = vec![changed; 16];
        let calls = std::cell::Cell::new(0);
        let lookup = |source_labels: &BTreeSet<String>| {
            calls.set(calls.get() + 1);
            assert_eq!(source_labels, &expected);
            HashMap::new()
        };

        let _ = classify_burst(&paths, &home, &lookup);
        assert_eq!(calls.get(), 1);
        assert_eq!(expected.len(), 45);
    }

    #[test]
    fn a_database_path_under_an_agents_root_is_a_database_agent() {
        let home = PathBuf::from("/home/avery");
        let db_path = home.join(".cursor/state.vscdb");
        let roots = [(AgentKind::Cursor, root("/home/avery/.cursor", true))];
        let matches = HashMap::new();

        assert_eq!(
            classify_path(&db_path, &home, &roots, &matches),
            ClassifiedPath::DatabaseAgent(AgentKind::Cursor)
        );
        let wal = home.join(".cursor/state.vscdb-wal");
        assert_eq!(
            classify_path(&wal, &home, &roots, &matches),
            ClassifiedPath::DatabaseAgent(AgentKind::Cursor)
        );
        let journal = home.join(".cursor/state.vscdb-journal");
        assert_eq!(
            classify_path(&journal, &home, &roots, &matches),
            ClassifiedPath::DatabaseAgent(AgentKind::Cursor)
        );
    }

    #[test]
    fn codex_title_store_changes_refresh_titles_only() {
        let home = PathBuf::from("/home/avery");
        let lookup = |_: &BTreeSet<String>| HashMap::new();
        let paths = [
            home.join(".codex/state_5.sqlite"),
            home.join(".codex/state_5.sqlite-wal"),
            home.join(".codex/session_index.jsonl"),
        ];

        let work = classify_burst(&paths, &home, &lookup);

        assert_eq!(work.title_agents, BTreeSet::from([AgentKind::Codex]));
        assert!(work.sessions.is_empty());
        assert!(work.agents.is_empty());
        assert!(work.db_agents.is_empty());
    }

    #[test]
    fn unrelated_codex_metadata_does_not_request_work() {
        let home = PathBuf::from("/home/avery");
        let lookup = |_: &BTreeSet<String>| HashMap::new();

        let work = classify_burst(&[home.join(".codex/config.toml")], &home, &lookup);

        assert!(work.is_empty());
    }

    #[test]
    fn a_non_database_path_under_an_agents_root_is_a_plain_agent() {
        let home = PathBuf::from("/home/avery");
        let path = home.join(".codex/sessions/2026/08/01/rollout.jsonl");
        let roots = [(AgentKind::Codex, root("/home/avery/.codex", true))];
        let matches = HashMap::new();

        assert_eq!(
            classify_path(&path, &home, &roots, &matches),
            ClassifiedPath::Agent(AgentKind::Codex)
        );
    }

    #[test]
    fn an_unclaimed_path_is_ignored() {
        let path = PathBuf::from("/home/avery/Downloads/random.txt");
        let roots: [(AgentKind, WatchRoot); 0] = [];
        let matches = HashMap::new();

        assert_eq!(
            classify_path(&path, Path::new("/home/avery"), &roots, &matches),
            ClassifiedPath::Ignored
        );
    }

    #[test]
    fn a_burst_folds_into_all_three_buckets_and_counts_ignored() {
        let home = PathBuf::from("/home/avery");
        let session_path = home.join(".claude/projects/demo/known.jsonl");
        let db_path = cursor_watch_root(&home).join("state.vscdb");
        let agent_path = home.join(".codex/sessions/2026/08/01/rollout.jsonl");
        let unclaimed = PathBuf::from("/home/avery/Downloads/random.txt");

        let expected_key = key(&session_path.to_string_lossy());
        let lookup = lookup_for(expected_key.clone());

        let work = classify_burst(
            &[session_path, db_path, agent_path, unclaimed],
            &home,
            &lookup,
        );
        assert_eq!(work.sessions, BTreeSet::from([expected_key]));
        assert_eq!(work.agents, BTreeSet::from([AgentKind::Codex]));
        assert_eq!(work.db_agents, BTreeSet::from([AgentKind::Cursor]));
    }

    #[test]
    fn an_agent_with_both_plain_and_database_evidence_keeps_only_the_plain_classification() {
        let home = PathBuf::from("/home/avery");
        let cursor_root = cursor_watch_root(&home);
        let db_path = cursor_root.join("state.vscdb");
        let plain_path = cursor_root.join("some-other-file.json");
        let lookup = |_: &BTreeSet<String>| HashMap::new();

        let work = classify_burst(&[db_path, plain_path], &home, &lookup);
        assert_eq!(work.agents, BTreeSet::from([AgentKind::Cursor]));
        assert!(work.db_agents.is_empty());
    }

    /// Claude's desktop manifest root for `home`, through the real registry.
    fn claude_manifest_root(home: &Path) -> PathBuf {
        Explorers::DISK
            .watch_roots_for(&AgentKind::Claude, home)
            .into_iter()
            .map(|root| root.path)
            .find(|path| path.ends_with("claude-code-sessions"))
            .expect("Claude watches its desktop manifests")
    }

    #[test]
    fn the_claude_desktop_manifest_is_quiet_rediscovery_not_activity() {
        let home = PathBuf::from("/home/avery");
        let manifest = claude_manifest_root(&home).join("tab/pane/local_abc.json");
        let lookup = |_: &BTreeSet<String>| HashMap::new();

        let work = classify_burst(&[manifest], &home, &lookup);
        assert_eq!(work.quiet_agents, BTreeSet::from([AgentKind::Claude]));
        assert!(work.agents.is_empty());
        assert!(!work.is_empty());
    }

    /// Claude Desktop's Cowork session tree for `home`, through the real
    /// registry.
    fn claude_cowork_root(home: &Path) -> PathBuf {
        Explorers::DISK
            .watch_roots_for(&AgentKind::Claude, home)
            .into_iter()
            .map(|root| root.path)
            .find(|path| path.ends_with("local-agent-mode-sessions"))
            .expect("Claude watches its Cowork sessions")
    }

    #[test]
    fn a_cowork_audit_log_is_quiet_but_a_nested_transcript_is_activity() {
        let home = PathBuf::from("/home/avery");
        let workspace = claude_cowork_root(&home).join("org/account/local_ws");
        let audit = workspace.join("audit.jsonl");
        let lookup = |_: &BTreeSet<String>| HashMap::new();

        let work = classify_burst(std::slice::from_ref(&audit), &home, &lookup);
        assert_eq!(work.quiet_agents, BTreeSet::from([AgentKind::Claude]));
        assert!(work.agents.is_empty());

        for transcript in [
            workspace.join(".claude/projects/-home-avery-demo/new.jsonl"),
            claude_manifest_root(&home)
                .join("org/account/local_ws/.claude/projects/-home-avery-demo/new.jsonl"),
        ] {
            let work = classify_burst(&[audit.clone(), transcript], &home, &lookup);
            assert_eq!(work.agents, BTreeSet::from([AgentKind::Claude]));
            assert!(work.quiet_agents.is_empty());
        }
    }

    #[test]
    fn a_quiet_path_adds_nothing_to_an_agent_the_burst_already_rediscovers() {
        let home = PathBuf::from("/home/avery");
        let manifest = claude_manifest_root(&home).join("tab/pane/local_abc.json");
        let transcript = home.join(".claude/projects/demo/new.jsonl");
        let lookup = |_: &BTreeSet<String>| HashMap::new();

        let work = classify_burst(&[manifest, transcript], &home, &lookup);
        assert_eq!(work.agents, BTreeSet::from([AgentKind::Claude]));
        assert!(work.quiet_agents.is_empty());
    }

    #[test]
    fn a_quiet_agent_shares_the_rediscovery_floor() {
        let mut floors = Floors::default();
        let now = Instant::now();
        let mut work = ScopedWork::default();
        work.quiet_agents.insert(AgentKind::Claude);

        let (run_now, deferred, _) = floors.admit(work, now);
        assert_eq!(run_now.quiet_agents, BTreeSet::from([AgentKind::Claude]));
        assert!(deferred.quiet_agents.is_empty());

        // The quiet run stamps the same floor a plain rediscovery reads.
        let mut work = ScopedWork::default();
        work.agents.insert(AgentKind::Claude);
        let (run_now, deferred, _) = floors.admit(work, now + Duration::from_secs(1));
        assert!(run_now.agents.is_empty());
        assert_eq!(deferred.agents, BTreeSet::from([AgentKind::Claude]));
    }

    #[test]
    fn owning_agent_picks_the_longest_matching_root() {
        let roots = [
            (AgentKind::Cline, root("/home/avery/.config/Code", true)),
            (
                AgentKind::Cline,
                root("/home/avery/.config/Code/User/globalStorage/cline", true),
            ),
        ];
        let path =
            PathBuf::from("/home/avery/.config/Code/User/globalStorage/cline/tasks/1/api.json");
        assert_eq!(owning_agent(&path, &roots), Some(AgentKind::Cline));

        let outside = PathBuf::from("/home/avery/.config/Code/User/settings.json");
        assert_eq!(owning_agent(&outside, &roots), Some(AgentKind::Cline));

        let unrelated = PathBuf::from("/home/avery/.codex/sessions/x.jsonl");
        assert_eq!(owning_agent(&unrelated, &roots), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_is_deferred_inside_its_floor_and_admitted_after() {
        let mut floors = Floors::default();
        let session_key = key("/home/avery/.claude/projects/demo/x.jsonl");
        let mut work = ScopedWork::default();
        work.sessions.insert(session_key.clone());

        let t0 = Instant::now();
        let (run_now, deferred, _due) = floors.admit(work.clone(), t0);
        assert_eq!(run_now.sessions, BTreeSet::from([session_key.clone()]));
        assert!(deferred.sessions.is_empty());

        tokio::time::advance(Duration::from_secs(5)).await;
        let (run_now, deferred, due) = floors.admit(work.clone(), Instant::now());
        assert!(run_now.sessions.is_empty(), "still inside the 10s floor");
        assert_eq!(deferred.sessions, BTreeSet::from([session_key.clone()]));
        assert_eq!(due, Some(t0 + TARGETED_MIN_INTERVAL));

        tokio::time::advance(Duration::from_secs(5)).await;
        let (run_now, deferred, _due) = floors.admit(work, Instant::now());
        assert_eq!(run_now.sessions, BTreeSet::from([session_key]));
        assert!(deferred.sessions.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_uses_the_twenty_second_floor() {
        let mut floors = Floors::default();
        let mut work = ScopedWork::default();
        work.agents.insert(AgentKind::Codex);

        let t0 = Instant::now();
        floors.admit(work.clone(), t0);

        tokio::time::advance(AGENT_REDISCOVER_MIN_INTERVAL - Duration::from_secs(1)).await;
        let (run_now, deferred, _due) = floors.admit(work.clone(), Instant::now());
        assert!(run_now.agents.is_empty());
        assert_eq!(deferred.agents, BTreeSet::from([AgentKind::Codex]));

        tokio::time::advance(Duration::from_secs(1)).await;
        let (run_now, _deferred, _due) = floors.admit(work, Instant::now());
        assert_eq!(run_now.agents, BTreeSet::from([AgentKind::Codex]));
    }

    #[tokio::test(start_paused = true)]
    async fn indexed_titles_use_the_ten_second_floor() {
        let mut floors = Floors::default();
        let mut work = ScopedWork::default();
        work.title_agents.insert(AgentKind::Codex);

        let t0 = Instant::now();
        floors.admit(work.clone(), t0);

        tokio::time::advance(TITLE_REFRESH_MIN_INTERVAL - Duration::from_secs(1)).await;
        let (run_now, deferred, _) = floors.admit(work.clone(), Instant::now());
        assert!(run_now.title_agents.is_empty());
        assert_eq!(deferred.title_agents, BTreeSet::from([AgentKind::Codex]));

        tokio::time::advance(Duration::from_secs(1)).await;
        let (run_now, _, _) = floors.admit(work, Instant::now());
        assert_eq!(run_now.title_agents, BTreeSet::from([AgentKind::Codex]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_database_agent_uses_the_thirty_second_floor() {
        let mut floors = Floors::default();
        let mut work = ScopedWork::default();
        work.db_agents.insert(AgentKind::Cursor);

        let t0 = Instant::now();
        floors.admit(work.clone(), t0);

        tokio::time::advance(AGENT_REDISCOVER_MIN_INTERVAL).await;
        let (run_now, deferred, _due) = floors.admit(work.clone(), Instant::now());
        assert!(
            run_now.db_agents.is_empty(),
            "the 20s agent floor must not admit a database agent early"
        );
        assert_eq!(deferred.db_agents, BTreeSet::from([AgentKind::Cursor]));

        tokio::time::advance(DB_AGENT_REDISCOVER_MIN_INTERVAL - AGENT_REDISCOVER_MIN_INTERVAL)
            .await;
        let (run_now, _deferred, _due) = floors.admit(work, Instant::now());
        assert_eq!(run_now.db_agents, BTreeSet::from([AgentKind::Cursor]));
    }

    #[tokio::test(start_paused = true)]
    async fn opencode_database_work_uses_a_two_second_floor() {
        let mut floors = Floors::default();
        let mut work = ScopedWork::default();
        work.db_agents
            .extend([AgentKind::OpenCode, AgentKind::Cursor]);

        let t0 = Instant::now();
        floors.admit(work.clone(), t0);

        tokio::time::advance(Duration::from_secs(2)).await;
        let (run_now, deferred, due) = floors.admit(work.clone(), Instant::now());
        assert_eq!(run_now.db_agents, BTreeSet::from([AgentKind::OpenCode]));
        assert_eq!(deferred.db_agents, BTreeSet::from([AgentKind::Cursor]));
        assert_eq!(due, Some(t0 + DB_AGENT_REDISCOVER_MIN_INTERVAL));

        let mut cursor_work = ScopedWork::default();
        cursor_work.db_agents.insert(AgentKind::Cursor);
        tokio::time::advance(DB_AGENT_REDISCOVER_MIN_INTERVAL - Duration::from_secs(3)).await;
        let (run_now, deferred, _due) = floors.admit(cursor_work.clone(), Instant::now());
        assert!(run_now.db_agents.is_empty());
        assert_eq!(deferred.db_agents, BTreeSet::from([AgentKind::Cursor]));

        tokio::time::advance(Duration::from_secs(1)).await;
        let (run_now, deferred, _due) = floors.admit(cursor_work, Instant::now());
        assert_eq!(run_now.db_agents, BTreeSet::from([AgentKind::Cursor]));
        assert!(deferred.db_agents.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn deferred_work_merges_with_newly_classified_work() {
        let mut floors = Floors::default();
        let session_a = key("/home/avery/.claude/projects/demo/a.jsonl");
        let session_b = key("/home/avery/.claude/projects/demo/b.jsonl");

        let mut first = ScopedWork::default();
        first.sessions.insert(session_a.clone());
        let t0 = Instant::now();
        floors.admit(first.clone(), t0);

        // A second burst for the same session inside its floor is deferred,
        // not dropped.
        tokio::time::advance(Duration::from_secs(1)).await;
        let (run_now, deferred_a, _due) = floors.admit(first, Instant::now());
        assert!(run_now.sessions.is_empty(), "still inside the 10s floor");
        assert_eq!(deferred_a.sessions, BTreeSet::from([session_a.clone()]));

        // The deferred session merges with a newly classified one.
        let mut pending = ScopedWork::default();
        pending.merge(deferred_a);
        let mut second = ScopedWork::default();
        second.sessions.insert(session_b.clone());
        pending.merge(second);

        assert_eq!(
            pending.sessions,
            BTreeSet::from([session_a.clone(), session_b.clone()])
        );

        // Once session_a's floor elapses, both are admitted together: the
        // never-before-seen session_b was never inside a floor at all.
        tokio::time::advance(TARGETED_MIN_INTERVAL - Duration::from_secs(1)).await;
        let (run_now, deferred, _due) = floors.admit(pending, Instant::now());
        assert!(
            deferred.sessions.is_empty(),
            "b was never admitted before, so it is due immediately"
        );
        assert_eq!(run_now.sessions, BTreeSet::from([session_a, session_b]));
    }
}
