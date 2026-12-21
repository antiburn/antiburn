use std::collections::HashSet;

use super::*;
use crate::consent::{git_project_access, guarded_main_repo_root, project_path_access};
use crate::store::{ExcludedSessionGroup, RepositoryPolicySnapshot, model::PiCheckoutCheck};

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreparationStage {
    Identity,
    Filter,
    Title,
    Git,
    DeferralPublication,
    Fingerprint,
    FingerprintCommit,
}

#[cfg(test)]
pub(super) struct PreparationHooks {
    pub stage: PreparationStage,
    pub blocked: HashSet<String>,
    pub panic: HashSet<String>,
    pub panic_once: AtomicBool,
    pub entered: tokio::sync::mpsc::UnboundedSender<String>,
    pub release: tokio::sync::Semaphore,
}

#[cfg(test)]
impl PreparationHooks {
    pub async fn wait(&self, log: &SessionLog, stage: PreparationStage) {
        self.wait_for_label(&log.source_label(), stage).await;
    }

    pub async fn wait_for_label(&self, label: &str, stage: PreparationStage) {
        if stage != self.stage {
            return;
        }
        if self.blocked.contains(label) {
            self.entered
                .send(label.to_owned())
                .expect("barrier receiver stays open");
            self.release
                .acquire()
                .await
                .expect("barrier stays open")
                .forget();
        }
        if self.panic.contains(label) && self.panic_once.swap(false, Ordering::SeqCst) {
            panic!("synthetic preparation panic");
        }
    }
}

#[derive(Debug)]
pub(super) struct PreparedDescription {
    pub(super) log: SessionLog,
    pub(super) previous: Option<SessionRecord>,
    pub(super) outcome: PreparationOutcome,
    pub(super) gate: GateCounts,
}

#[derive(Debug)]
pub(super) enum PreparationOutcome {
    Accepted {
        record: Box<SessionRecord>,
        changed: bool,
        checkout: Option<PiCheckoutCheck>,
    },
    ProjectDeferred {
        record: Box<SessionRecord>,
        changed: bool,
        path: PathBuf,
        access: ProjectAccessDecision,
    },
    Rejected(SessionKey),
    ExcludedRepository(SessionKey, ExcludedSessionGroup),
    OutsideWindow,
    Skipped,
}

pub(super) struct PreparationPolicy<'a> {
    pub(super) store: &'a Store,
    pub(super) repository: &'a RepositoryPolicySnapshot,
    pub(super) non_repository_cwds: Option<&'a NonRepositoryCwds>,
}

/// Prepare one candidate under the caller's fixed cutoff and policy snapshot.
#[cfg(test)]
pub(super) async fn prepare_description(
    log: SessionLog,
    home: PathBuf,
    ignored: HashSet<String>,
    previous: Option<SessionRecord>,
    cutoff: Option<i64>,
) -> PreparedDescription {
    let descriptions = prepare_description_logs(
        vec![log.clone()],
        &previous
            .iter()
            .map(|record| {
                (
                    SessionActivityKey::new(
                        record.key.environment_key.clone(),
                        record.key.agent.clone(),
                        record.source_label.clone(),
                    ),
                    record.clone(),
                )
            })
            .collect(),
    )
    .await
    .expect("source identity preparation has no store writes");
    let Some(description) = descriptions.into_iter().next() else {
        return PreparedDescription {
            log,
            previous,
            outcome: PreparationOutcome::Skipped,
            gate: GateCounts::default(),
        };
    };
    let store = Store::open_in_memory(&home).unwrap();
    let mut repository = store.repository_policy_snapshot().unwrap();
    repository.ignored_paths = ignored;
    prepare_description_with_read(
        description,
        home,
        previous,
        cutoff,
        PreparationPolicy {
            store: &store,
            repository: &repository,
            non_repository_cwds: None,
        },
        None,
    )
    .await
}

pub(super) async fn prepare_description_with_read(
    mut description: DescriptionLog,
    home: PathBuf,
    previous: Option<SessionRecord>,
    cutoff: Option<i64>,
    policy: PreparationPolicy<'_>,
    #[cfg(test)] hooks: Option<Arc<PreparationHooks>>,
) -> PreparedDescription {
    let log = description.log.clone();
    #[cfg(test)]
    if let Some(hooks) = &hooks {
        hooks.wait(&log, PreparationStage::Filter).await;
    }
    let mut gate = GateCounts::default();
    let activity = if let Some(cutoff) = cutoff {
        // Expired files can exit before the final reuse check. A recent
        // rewrite must still have a chance to enter the window.
        if description.read.is_none()
            && matches!(log.source, SessionSource::File(_))
            && let Some(record) = previous.as_ref()
            && record.updated_at_epoch.is_some_and(|at| at < cutoff)
            && stat_activity_cursor(&log, record, description.pi_children.as_deref())
                .await
                .as_ref()
                != Some(&record.activity_cursor)
        {
            description.read = scan_read(&log).await;
            description.pi_children = None;
        }
        let cached = previous.as_ref().filter(|record| {
            description.read.is_none()
                && matches!(log.source, SessionSource::File(_))
                && record.key == description.key
                && record.activity_source == "event"
        });
        let (mut updated_at_epoch, mut activity_source, activity_cursor) = if let Some(record) =
            cached
        {
            (
                record.updated_at_epoch,
                record.activity_source.clone(),
                record.activity_cursor.clone(),
            )
        } else {
            let listed;
            let children = if let Some(children) = &description.pi_children {
                children
            } else {
                listed = subagent_children_for(&log).await;
                &listed
            };
            semantic_activity_for_log(&log, previous.as_ref(), children, description.read.as_ref())
                .await
        };
        let mut window_uncertain = activity_source == "unknown"
            && activity_cursor.is_empty()
            && matches!(log.source, SessionSource::File(_))
            && description.read.is_some();
        if activity_source != "unknown" && updated_at_epoch.is_some_and(|at| at < cutoff) {
            match folder_evidence::codex_window_activity(policy.store, &description, unix_now())
                .await
            {
                Some((Some(at), _)) if at >= cutoff => {
                    updated_at_epoch = Some(at);
                    activity_source = "event".into();
                }
                Some((_, false)) => {
                    updated_at_epoch = None;
                    activity_source = "unknown".into();
                    window_uncertain = true;
                }
                _ => {
                    if previous.is_none() {
                        cold_pi::remember_expired(&description, cutoff, unix_now()).await;
                    }
                    return PreparedDescription {
                        log,
                        previous,
                        outcome: PreparationOutcome::OutsideWindow,
                        gate,
                    };
                }
            }
        }
        Some(CandidateActivity {
            updated_at_epoch,
            activity_source,
            activity_cursor,
            window_uncertain,
        })
    } else {
        None
    };
    #[cfg(test)]
    if let Some(hooks) = &hooks {
        hooks.wait(&log, PreparationStage::Title).await;
    }
    let had_read = description.read.is_some();
    let indexed_title = if description.admission_revision.is_none() {
        indexed_title_for_candidate(&mut description, previous.as_ref()).await
    } else {
        None
    };
    let refreshed_for_title = !had_read && description.read.is_some();
    let (_, described, changed) = describe_candidate_with_read(
        description,
        home,
        previous.clone(),
        activity.filter(|_| !refreshed_for_title),
        indexed_title,
        Instant::now(),
    )
    .await;
    let outcome = match described {
        DescribeOutcome::Session(record) => {
            #[cfg(test)]
            if let Some(hooks) = &hooks {
                hooks.wait(&log, PreparationStage::Git).await;
            }
            admit_record(record, changed, previous.as_ref(), &policy, &mut gate).await
        }
        DescribeOutcome::Subagent(key) => {
            gate.subagent += 1;
            PreparationOutcome::Rejected(key)
        }
        DescribeOutcome::Skip => PreparationOutcome::Skipped,
    };
    PreparedDescription {
        log,
        previous,
        outcome,
        gate,
    }
}

pub(super) async fn indexed_title_for_candidate(
    description: &mut DescriptionLog,
    previous: Option<&SessionRecord>,
) -> Option<ResolvedTitle> {
    let log = &description.log;
    let key = &description.key;
    if !should_batch_indexed_title(log) {
        return None;
    }
    if log.agent_type == AgentKind::Codex {
        let SessionSource::File(path) = &log.source else {
            return None;
        };
        let mut titles = codex_titles::for_rollouts([(key, path.as_path())]).await;
        let title = titles.remove(key)?;
        if title.is_none()
            && description.read.is_none()
            && previous.is_some_and(codex_titles::has_indexed_title)
        {
            description.read = scan_read(log).await;
        }
        return title;
    }
    if key.provider_session_id() != key.session_id {
        return None;
    }
    Explorers::DISK
        .get(&log.agent_type)
        .indexed_session_title(&key.session_id)
        .await
}

async fn admit_record(
    mut record: Box<SessionRecord>,
    mut changed: bool,
    previous: Option<&SessionRecord>,
    policy: &PreparationPolicy<'_>,
    gate: &mut GateCounts,
) -> PreparationOutcome {
    let ignored = &policy.repository.ignored_paths;
    let git_access =
        |path: &std::path::Path| git_project_access(policy.store, policy.repository, path);
    let path_access =
        |path: &std::path::Path| project_path_access(policy.store, policy.repository, path);
    let previous = previous.filter(|previous| {
        previous.key == record.key
            && previous.source_kind == record.source_kind
            && same_group_source_label(&record, &previous.source_label)
    });
    let claude_file = record.source_kind == "file" && record.key.agent == AgentKind::Claude.slug();
    let unrecorded_claude_cwd =
        claude_file && record.recorded_cwd.as_deref().is_none_or(str::is_empty);
    if unrecorded_claude_cwd {
        // Metadata parsing can also infer a path from the workspace key.
        record.cwd = None;
        changed |= previous.is_some_and(|previous| previous.cwd.is_some());
    } else if record.recorded_cwd.is_none() && record.cwd.is_none() {
        record.cwd = previous.and_then(|record| record.cwd.clone());
    }
    let historical_root = previous
        .filter(|previous| {
            previous.cwd == record.cwd
                || (unrecorded_claude_cwd && previous.recorded_cwd.as_deref() == Some(""))
        })
        .and_then(|previous| previous.project_root.as_deref());
    let excluded_root = policy
        .repository
        .excluded_session_groups
        .get(&record.key)
        .filter(|group| {
            group.source_kind == record.source_kind
                && same_group_source_label(&record, &group.source_label)
                // Older Claude rows could save an inferred CWD. The exact
                // transcript still owns its exclusion without that path.
                && (group.cwd == record.cwd || unrecorded_claude_cwd)
        })
        .map(|group| group.project_root.as_str());
    if [record.cwd.as_deref(), historical_root, excluded_root]
        .into_iter()
        .flatten()
        .any(|path| repositories::project_path_is_ignored(ignored, path))
    {
        gate.ignored += 1;
        return PreparationOutcome::Rejected(record.key);
    }
    let tracked_pi = tracks_pi_checkout(&record);
    let same_pi_cwd =
        tracked_pi && previous.is_some_and(|previous| previous.recorded_cwd == record.recorded_cwd);
    let pending_checkout = if historical_root.is_none() && same_pi_cwd {
        let key = record.key.clone();
        match store_task(policy.store, move |store| store.pi_checkout_pending(&key)).await {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(%error, "could not read pending Pi checkout check");
                true
            }
        }
    } else {
        false
    };
    // A finished check binds this session to its original display group.
    // A pending check never proved the checkout and must retry after a grant.
    if historical_root.is_some() || (same_pi_cwd && !pending_checkout) {
        changed |= set_project_root(&mut record, historical_root);
        return PreparationOutcome::Accepted {
            record,
            changed,
            checkout: None,
        };
    }
    let mut cwd = record.cwd.clone();
    if cwd.is_none() && claude_file {
        match scanner::resolve_claude_project_cwd_with_policy(
            std::path::Path::new(&record.source_label),
            &AgentKind::Claude,
            &path_access,
        )
        .await
        {
            // Use the inferred path for grouping only. Local checks use the
            // stored CWD to select a live workspace.
            Ok(resolved) => cwd = resolved.map(|path| path.to_string_lossy().into_owned()),
            Err((project, access)) => {
                changed |= set_project_root(&mut record, historical_root);
                return defer_project(record, changed, project, access, ignored, gate);
            }
        }
    }
    let Some(cwd) = cwd else {
        changed |= set_project_root(&mut record, historical_root);
        return PreparationOutcome::Accepted {
            record,
            changed,
            checkout: None,
        };
    };
    if repositories::project_path_is_ignored(ignored, &cwd) {
        gate.ignored += 1;
        return PreparationOutcome::Rejected(record.key);
    }
    let project = resolve_session_checkout(
        &record,
        &cwd,
        &git_access,
        &path_access,
        policy
            .non_repository_cwds
            .filter(|_| record.key.environment_key == "native"),
    )
    .await;
    let check_checkout = tracked_pi && (!same_pi_cwd || pending_checkout);
    let mut checkout_check = None;
    let root = match project {
        Ok(CheckoutResolution::Repository {
            root: checkout,
            direct,
        }) => {
            if repositories::project_path_is_ignored(ignored, &checkout.to_string_lossy()) {
                gate.ignored += 1;
                return excluded_repository(*record, checkout);
            }
            match guarded_main_repo_root(&checkout, &git_access, &path_access).await {
                Ok(root) => {
                    if repositories::project_path_is_ignored(ignored, &root.to_string_lossy()) {
                        gate.ignored += 1;
                        return excluded_repository(*record, root);
                    }
                    if check_checkout {
                        if direct && record.recorded_cwd.as_deref() == Some(cwd.as_str()) {
                            match checkout_observation::observe(&checkout, &root, &git_access).await
                            {
                                Some(observed) => {
                                    checkout_check =
                                        Some(PiCheckoutCheck::Finished(Some(observed)));
                                }
                                None => {
                                    checkout_check = Some(PiCheckoutCheck::Deferred);
                                }
                            }
                        } else {
                            checkout_check = Some(PiCheckoutCheck::Finished(None));
                        }
                    }
                    Ok(Some(root))
                }
                Err(deferred) => Err(deferred),
            }
        }
        Ok(CheckoutResolution::NotRepository) => {
            checkout_check = check_checkout.then_some(PiCheckoutCheck::Finished(None));
            Ok(None)
        }
        Ok(CheckoutResolution::Retry) => {
            checkout_check = check_checkout.then_some(PiCheckoutCheck::Deferred);
            Ok(None)
        }
        Err(deferred) => Err(deferred),
    };
    let root = match root {
        Ok(root) => root.map(|path| path.to_string_lossy().into_owned()),
        Err((path, access)) => {
            changed |= set_project_root(&mut record, historical_root);
            return defer_project(record, changed, path, access, ignored, gate);
        }
    };
    let root = if matches!(checkout_check, Some(PiCheckoutCheck::Deferred)) {
        None
    } else {
        root.as_deref()
    };
    changed |= set_project_root(&mut record, root);
    PreparationOutcome::Accepted {
        record,
        changed,
        checkout: checkout_check,
    }
}

/// Keep a verified Git match so losing the checkout cannot bypass its exclusion.
fn excluded_repository(record: SessionRecord, root: PathBuf) -> PreparationOutcome {
    PreparationOutcome::ExcludedRepository(
        record.key,
        ExcludedSessionGroup {
            source_kind: record.source_kind,
            source_label: record.source_label,
            cwd: record.cwd,
            project_root: root.to_string_lossy().into_owned(),
        },
    )
}

/// Only native Pi transcripts with a recorded working directory track checkout checks.
pub(super) fn tracks_pi_checkout(record: &SessionRecord) -> bool {
    record.key.agent == AgentKind::Pi.slug()
        && record.key.environment_key == "native"
        && record.source_kind == "file"
        && record
            .recorded_cwd
            .as_deref()
            .is_some_and(|cwd| !cwd.is_empty())
}

/// A verified native OpenCode key stays bound to one database across a format
/// upgrade. Other sources must retain their exact labels.
fn same_group_source_label(record: &SessionRecord, saved_label: &str) -> bool {
    use crate::store::native_opencode_sqlite_format;

    saved_label == record.source_label
        || (native_opencode_sqlite_format(&record.key, &record.source_kind, saved_label).is_some()
            && native_opencode_sqlite_format(
                &record.key,
                &record.source_kind,
                &record.source_label,
            )
            .is_some())
}

/// Return whether the session's display grouping needs a database update.
fn set_project_root(record: &mut SessionRecord, root: Option<&str>) -> bool {
    if record.project_root.as_deref() == root {
        return false;
    }
    record.project_root = root.map(str::to_owned);
    true
}

fn defer_project(
    record: Box<SessionRecord>,
    changed: bool,
    path: PathBuf,
    access: ProjectAccessDecision,
    ignored: &HashSet<String>,
    gate: &mut GateCounts,
) -> PreparationOutcome {
    if repositories::project_path_is_ignored(ignored, &path.to_string_lossy()) {
        gate.ignored += 1;
        return PreparationOutcome::Rejected(record.key);
    }
    PreparationOutcome::ProjectDeferred {
        record,
        changed,
        path,
        access,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::path::Path;
    use std::process::Command;

    const SESSION_ID: &str = "preparation-fixture";
    const EVENT_TIME: &str = "2026-08-01T10:01:00Z";

    struct Fixture {
        home: tempfile::TempDir,
        cwd: PathBuf,
        log: SessionLog,
    }

    impl Fixture {
        fn new() -> Self {
            let home = tempfile::tempdir().expect("create fixture home");
            let root = home.path().canonicalize().expect("canonical fixture home");
            let cwd = root.join("workspace");
            std::fs::create_dir(&cwd).expect("create session folder");
            let project = root.join(".claude/projects/-synthetic-workspace");
            std::fs::create_dir_all(&project).expect("create Claude project folder");
            let fixture = Self {
                home,
                cwd,
                log: SessionLog {
                    agent_type: AgentKind::Claude,
                    source: SessionSource::File(project.join(format!("{SESSION_ID}.jsonl"))),
                    updated_at: Some(event_epoch() + 60 * 86_400),
                    environment: DiscoveryEnvironment::Native,
                },
            };
            fixture.write_events(&[
                fixture.user_event(),
                json!({
                    "type": "custom-title",
                    "customTitle": "Repair the synthetic build",
                    "timestamp": "2026-10-01T10:01:00Z",
                }),
            ]);
            fixture
        }

        fn user_event(&self) -> Value {
            json!({
                "type": "user",
                "sessionId": SESSION_ID,
                "cwd": self.cwd,
                "timestamp": EVENT_TIME,
                "message": {"role": "user", "content": "Repair the synthetic build"},
            })
        }

        fn write_events(&self, events: &[Value]) {
            let SessionSource::File(path) = &self.log.source else {
                panic!("fixture has a file source");
            };
            let content = events
                .iter()
                .map(|event| format!("{event}\n"))
                .collect::<String>();
            std::fs::write(path, content).expect("write synthetic Claude transcript");
        }

        fn home(&self) -> PathBuf {
            self.home.path().to_path_buf()
        }
    }

    fn event_epoch() -> i64 {
        time::OffsetDateTime::parse(EVENT_TIME, &time::format_description::well_known::Rfc3339)
            .expect("parse fixture timestamp")
            .unix_timestamp()
    }

    #[tokio::test]
    async fn scoped_opencode_retains_the_saved_group_across_format_upgrade() {
        use crate::store::selected_source::OpenCodeDatabaseBinding;

        let fixture = Fixture::new();
        let DescribeOutcome::Session(mut record) =
            describe_one(fixture.log.clone(), &fixture.home(), None).await
        else {
            panic!("expected a synthetic session record");
        };
        record.key = OpenCodeDatabaseBinding {
            database_path: fixture.home().join("opencode.db"),
            file_identity: "synthetic-database".into(),
        }
        .session_key(SESSION_ID);
        record.source_kind = "providerDb".into();
        record.source_label =
            crate::store::selected_source::opencode_v2_source_label(&record.key.session_id);
        let legacy = format!("opencode:{}", record.key.session_id);
        assert!(same_group_source_label(&record, &legacy));
        assert!(!same_group_source_label(
            &record,
            "opencode:another-session"
        ));
        record.key.environment_key = "wsl:test".into();
        assert!(!same_group_source_label(&record, &legacy));
    }

    fn git_command(cwd: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run fixture Git command");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn accepted(prepared: PreparedDescription) -> (Box<SessionRecord>, bool) {
        match prepared.outcome {
            PreparationOutcome::Accepted {
                record, changed, ..
            } => (record, changed),
            outcome => panic!("expected an accepted session, got {outcome:?}"),
        }
    }

    fn assert_rejected(prepared: &PreparedDescription) {
        assert!(
            matches!(
                &prepared.outcome,
                PreparationOutcome::Rejected(key) | PreparationOutcome::ExcludedRepository(key, _)
                    if key == &SessionKey::new("native", AgentKind::Claude.slug(), SESSION_ID)
            ),
            "expected fixture rejection, got {:?}",
            prepared.outcome
        );
    }

    #[tokio::test]
    async fn production_preparation_accepts_a_repository_and_reuses_its_record() {
        let fixture = Fixture::new();
        git_command(&fixture.cwd, &["init", "-q"]);
        let first = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            Some(event_epoch()),
        )
        .await;
        assert_eq!(first.log.source_label(), fixture.log.source_label());
        assert!(first.previous.is_none());
        assert_eq!(first.gate, GateCounts::default());
        let (record, changed) = accepted(first);
        assert!(changed);
        assert_eq!(
            record.key,
            SessionKey::new("native", AgentKind::Claude.slug(), SESSION_ID)
        );
        assert_eq!(record.cwd.as_deref(), fixture.cwd.to_str());
        assert_eq!(record.project_root.as_deref(), fixture.cwd.to_str());
        assert_eq!(record.title.as_deref(), Some("Repair the synthetic build"));
        assert_eq!(record.updated_at_epoch, Some(event_epoch()));
        assert_eq!(record.activity_source, "event");
        assert!(!record.activity_cursor.is_empty());
        assert!(record.source_fingerprint.is_some());

        let previous = *record;
        let second = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            Some(previous.clone()),
            Some(event_epoch()),
        )
        .await;
        assert_eq!(second.previous.as_ref(), Some(&previous));
        let (reused, changed) = accepted(second);
        assert!(!changed);
        assert_eq!(*reused, previous);
    }

    #[tokio::test]
    async fn cached_git_miss_still_checks_access_and_expires_after_the_pass() {
        let fixture = Fixture::new();
        let cwd = fixture.cwd.to_str().unwrap();
        let DescribeOutcome::Session(record) =
            describe_one(fixture.log.clone(), &fixture.home(), None).await
        else {
            panic!("fixture must describe a session");
        };
        let allow = |_: &Path| ProjectAccessDecision::Allowed;
        let deny = |_: &Path| ProjectAccessDecision::DeferredUncertain;
        let cwds = NonRepositoryCwds::default();

        let root = resolve_session_checkout(&record, cwd, &allow, &allow, Some(&cwds)).await;
        assert_eq!(root, Ok(CheckoutResolution::NotRepository));
        assert!(cwds.lock().unwrap().contains(&fixture.cwd));
        let blocked = resolve_session_checkout(&record, cwd, &deny, &allow, Some(&cwds)).await;
        assert!(blocked.is_err());

        git_command(&fixture.cwd, &["init", "-q"]);
        let next_pass = NonRepositoryCwds::default();
        let root = resolve_session_checkout(&record, cwd, &allow, &allow, Some(&next_pass)).await;
        let Ok(CheckoutResolution::Repository { root, direct: true }) = root else {
            panic!("expected a direct checkout, got {root:?}");
        };
        assert_eq!(
            tokio::fs::canonicalize(root)
                .await
                .expect("canonical Git checkout"),
            fixture.cwd
        );
        assert!(next_pass.lock().unwrap().is_empty());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn claude_cwd_inference_retries_with_the_current_folder_grant() {
        const HOME_ENV: &str = "ANTIBURN_TEST_CLAUDE_GRANT_HOME";
        let Some(home) = std::env::var_os(HOME_ENV).map(PathBuf::from) else {
            let directory = tempfile::tempdir().unwrap();
            let home = directory.path().canonicalize().unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "scan::prepare::tests::claude_cwd_inference_retries_with_the_current_folder_grant",
                    "--nocapture",
                ])
                .env(HOME_ENV, &home)
                .env("HOME", &home)
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "isolated Claude grant regression failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };

        let cwd = home.join("Documents/project");
        std::fs::create_dir_all(&cwd).unwrap();
        git_command(&cwd, &["init", "-q"]);
        let slug = cwd.to_str().unwrap().replace('/', "-");
        let project = home.join(".claude/projects").join(slug);
        std::fs::create_dir_all(&project).unwrap();
        let source = project.join(format!("{SESSION_ID}.jsonl"));
        std::fs::write(
            &source,
            json!({
                "type": "user",
                "sessionId": SESSION_ID,
                "timestamp": EVENT_TIME,
                "message": {"role": "user", "content": "Inspect the project"},
            })
            .to_string(),
        )
        .unwrap();
        let log = SessionLog {
            agent_type: AgentKind::Claude,
            source: SessionSource::File(source),
            updated_at: Some(event_epoch()),
            environment: DiscoveryEnvironment::Native,
        };
        let DescribeOutcome::Session(record) = describe_one(log, &home, None).await else {
            panic!("expected the Claude transcript to describe a session");
        };
        assert!(record.cwd.is_none());

        let store = Store::open_in_memory(&home).unwrap();
        let snapshot = store.repository_policy_snapshot().unwrap();
        let denied = admit_record(
            record.clone(),
            false,
            None,
            &PreparationPolicy {
                store: &store,
                repository: &snapshot,
                non_repository_cwds: None,
            },
            &mut GateCounts::default(),
        )
        .await;
        let PreparationOutcome::ProjectDeferred {
            record: previous,
            access: ProjectAccessDecision::DeferredProtected(folder),
            ..
        } = denied
        else {
            panic!("expected missing cwd to defer for Documents, got {denied:?}");
        };
        assert_eq!(folder, "Documents");
        assert!(previous.cwd.is_none());

        store.grant_dir("Documents").unwrap();
        let snapshot = store.repository_policy_snapshot().unwrap();
        let allowed = admit_record(
            record,
            false,
            Some(&previous),
            &PreparationPolicy {
                store: &store,
                repository: &snapshot,
                non_repository_cwds: None,
            },
            &mut GateCounts::default(),
        )
        .await;
        let PreparationOutcome::Accepted {
            record: recovered,
            changed: true,
            ..
        } = allowed
        else {
            panic!("expected repository grouping after the grant, got {allowed:?}");
        };
        assert!(recovered.cwd.is_none());
        assert_eq!(recovered.recorded_cwd.as_deref(), Some(""));
        assert_eq!(recovered.project_root.as_deref(), cwd.to_str());
    }

    #[tokio::test]
    async fn production_preparation_uses_semantic_activity_for_the_fixed_cutoff() {
        let fixture = Fixture::new();
        git_command(&fixture.cwd, &["init", "-q"]);
        let initial = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            None,
        )
        .await;
        let previous = *accepted(initial).0;
        let outside = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            Some(previous.clone()),
            Some(event_epoch() + 1),
        )
        .await;
        assert!(matches!(outside.outcome, PreparationOutcome::OutsideWindow));
        assert_eq!(outside.previous, Some(previous));
        assert_eq!(outside.gate, GateCounts::default());

        let cold = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            Some(event_epoch() + 1),
        )
        .await;
        assert!(matches!(cold.outcome, PreparationOutcome::OutsideWindow));
    }

    #[tokio::test]
    async fn cold_pi_history_uses_owned_turns_and_applies_existing_exclusions() {
        let fixture = Fixture::new();
        let journal = fixture.home().join("synthetic_pi-thread.jsonl");
        let log = SessionLog {
            agent_type: AgentKind::Pi,
            source: SessionSource::File(journal.clone()),
            updated_at: Some(event_epoch() - 40 * 86_400),
            environment: DiscoveryEnvironment::Native,
        };
        let header = json!({
            "type":"session", "id":"pi-thread", "cwd":fixture.cwd, "version":3,
            "timestamp":"2026-06-15T10:01:00Z"
        });
        let turn = |time| {
            json!({
                "type":"message", "id":"turn", "timestamp":time,
                "message":{"role":"user", "content":"Inspect the synthetic project"}
            })
        };
        std::fs::write(&journal, format!("{header}\n{}\n", turn(EVENT_TIME))).unwrap();
        let fresh = prepare_description(
            log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            Some(event_epoch()),
        )
        .await;
        let (record, _) = accepted(fresh);
        assert_eq!(record.key.session_id, "pi-thread");
        assert_eq!(record.recorded_cwd.as_deref(), fixture.cwd.to_str());
        assert_eq!(record.updated_at_epoch, Some(event_epoch()));
        let excluded = prepare_description(
            log.clone(),
            fixture.home(),
            HashSet::from([fixture.cwd.to_string_lossy().into_owned()]),
            None,
            Some(event_epoch()),
        )
        .await;
        assert!(matches!(excluded.outcome, PreparationOutcome::Rejected(_)));

        std::fs::write(
            &journal,
            format!("{header}\n{}\n", turn("2026-06-15T10:01:00Z")),
        )
        .unwrap();
        let copied = prepare_description(
            SessionLog {
                updated_at: Some(event_epoch()),
                ..log
            },
            fixture.home(),
            HashSet::new(),
            None,
            Some(event_epoch()),
        )
        .await;
        assert!(matches!(copied.outcome, PreparationOutcome::OutsideWindow));
    }

    #[tokio::test]
    async fn a_completed_codex_edit_admits_a_cold_session_with_an_old_mtime() {
        let fixture = Fixture::new();
        let journal = fixture.home().join("thread.jsonl");
        let content = [
            json!({"type":"session_meta","ordinal":0,"payload":{"id":"thread","cli_version":"0.160.1",
                "source":"cli","thread_source":"user","history_mode":"paginated","cwd":fixture.cwd}}),
            json!({"type":"turn_context","ordinal":1,"payload":{"turn_id":"turn","cwd":fixture.cwd}}),
            json!({"type":"event_msg","ordinal":2,"timestamp":EVENT_TIME,"payload":{
                "type":"item_completed","thread_id":"thread","turn_id":"turn",
                "item":{"type":"FileChange","id":"edit","status":"completed",
                    "changes":{"README.md":{"type":"add","content":"synthetic"}}}
            }}),
        ].iter().map(|record| format!("{record}\n")).collect::<String>();
        std::fs::write(&journal, content).unwrap();
        let prepared = prepare_description(
            SessionLog {
                agent_type: AgentKind::Codex,
                source: SessionSource::File(journal),
                updated_at: Some(event_epoch() - 40 * 86_400),
                environment: DiscoveryEnvironment::Native,
            },
            fixture.home(),
            HashSet::new(),
            None,
            Some(event_epoch()),
        )
        .await;
        let (row, _) = accepted(prepared);
        assert_eq!(row.updated_at_epoch, Some(event_epoch()));
        assert_eq!(row.activity_source, "event");
    }

    #[tokio::test]
    async fn a_truncated_codex_preview_does_not_prove_expiry() {
        use std::io::{BufWriter, Write};

        let fixture = Fixture::new();
        let journal = fixture.home().join("thread.jsonl");
        let header = json!({"type":"session_meta","ordinal":0,"payload":{"id":"thread",
            "cli_version":"0.160.1","source":"cli","thread_source":"user",
            "history_mode":"paginated","cwd":fixture.cwd}});
        let turn = json!({"type":"turn_context","ordinal":1,"payload":{"turn_id":"turn","cwd":fixture.cwd}});
        let edit = json!({"type":"event_msg","ordinal":259,"timestamp":EVENT_TIME,"payload":{
            "type":"item_completed","thread_id":"thread","turn_id":"turn",
            "item":{"type":"FileChange","id":"edit","status":"completed",
                "changes":{"README.md":{"type":"add","content":"synthetic"}}}
        }});
        let mut file = BufWriter::new(std::fs::File::create(&journal).unwrap());
        writeln!(file, "{header}\n{turn}").unwrap();
        let padding = " ".repeat(64 * 1024);
        for ordinal in 2..259 {
            writeln!(
                file,
                r#"{{"type":"compacted","ordinal":{ordinal}}}{padding}"#
            )
            .unwrap();
        }
        writeln!(file, "{edit}").unwrap();
        file.into_inner().unwrap();

        let prepared = prepare_description(
            SessionLog {
                agent_type: AgentKind::Codex,
                source: SessionSource::File(journal),
                updated_at: Some(event_epoch() - 40 * 86_400),
                environment: DiscoveryEnvironment::Native,
            },
            fixture.home(),
            HashSet::new(),
            None,
            Some(event_epoch()),
        )
        .await;
        let (row, _) = accepted(prepared);
        assert_eq!(row.activity_source, "unknown");
        assert_eq!(row.updated_at_epoch, None);
    }

    #[tokio::test]
    async fn expired_pi_parent_recovers_on_worker_creation_and_append_with_one_roster_read() {
        use std::io::Write;
        let fixture = Fixture::new();
        let parent = fixture.cwd.join("fixture_parent.jsonl");
        let child = parent.with_extension("").join("batch/run-0/session.jsonl");
        let log = SessionLog {
            agent_type: AgentKind::Pi,
            source: SessionSource::File(parent.clone()),
            updated_at: Some(1),
            environment: DiscoveryEnvironment::Native,
        };
        let old = "2026-06-01T10:00:00Z";
        let lines = [
            json!({"type":"session","version":3,"id":"parent","timestamp":old,"cwd":fixture.cwd}),
            json!({"type":"message","id":"launch","parentId":null,"timestamp":old,
                "message":{"role":"assistant","content":[{"type":"toolCall","name":"subagent","id":"call"}]}}),
            json!({"type":"message","id":"result","parentId":"launch","timestamp":old,
                "message":{"role":"toolResult","toolCallId":"call","toolName":"subagent",
                "details":{"runId":"batch","results":[{"sessionFile":child,"index":0}]}}}),
        ];
        std::fs::write(
            &parent,
            lines
                .iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let cutoff = event_epoch();
        let scan = |previous| {
            prepare_description(
                log.clone(),
                fixture.home(),
                HashSet::new(),
                previous,
                Some(cutoff),
            )
        };
        let expired = scan(None).await;
        assert!(matches!(expired.outcome, PreparationOutcome::OutsideWindow));
        assert!(cold_pi::is_expired(&log, cutoff).await);
        std::fs::create_dir_all(child.parent().unwrap()).unwrap();
        let mut file = std::fs::File::create(&child).unwrap();
        writeln!(file, "{}", json!({"type":"session","version":3,"id":"child","timestamp":old,"parentSession":parent})).unwrap();
        writeln!(file, "{}", json!({"type":"message","id":"start","parentId":null,"timestamp":old,"message":{"role":"user"}})).unwrap();
        assert!(!cold_pi::is_expired(&log, cutoff).await);
        assert!(matches!(
            scan(None).await.outcome,
            PreparationOutcome::OutsideWindow
        ));
        writeln!(file, "{}", json!({"type":"message","id":"work","parentId":"start","timestamp":EVENT_TIME,"message":{"role":"assistant"}})).unwrap();
        drop(file);
        assert!(!cold_pi::is_expired(&log, cutoff).await);
        PI_ROSTER_READS.set(0);
        let (record, _) = accepted(scan(None).await);
        assert_eq!(record.updated_at_epoch, Some(cutoff));
        assert_eq!(record.subagent_count, 1);
        assert_eq!(PI_ROSTER_READS.get(), 1);
        PI_ROSTER_READS.set(0);
        let (record, changed) = accepted(scan(Some(*record)).await);
        assert!(!changed);
        assert_eq!(PI_ROSTER_READS.get(), 1);

        let mut legacy = *record;
        legacy.activity_cursor = activity_cursor(
            &parent,
            std::fs::metadata(&parent).unwrap().len(),
            &[(
                child.clone(),
                Some(std::fs::metadata(&child).unwrap().len()),
            )],
        );
        writeln!(
            std::fs::OpenOptions::new().append(true).open(&child).unwrap(),
            "{}",
            json!({"type":"custom","id":"padding","parentId":"work","timestamp":old,"data":"x".repeat(300_000)})
        ).unwrap();
        let (record, changed) = accepted(scan(Some(legacy)).await);
        assert!(changed);
        assert_eq!(record.updated_at_epoch, Some(cutoff));

        let original = std::fs::read_to_string(&child).unwrap();
        let replacement = child.with_extension("tmp");
        let rewritten = original.replace(EVENT_TIME, old);
        assert_eq!(original.len(), rewritten.len());
        // The same worker can rewrite its only recent event and grow.
        let extra =
            json!({"type":"custom","id":"more","parentId":"padding","timestamp":old,"data":"done"});
        std::fs::write(&child, format!("{original}{extra}\n")).unwrap();
        let (grown, _) = accepted(scan(Some(*record.clone())).await);
        assert_eq!(grown.updated_at_epoch, Some(cutoff));
        let mut later = *record.clone();
        later.updated_at_epoch = Some(cutoff + 60);
        let (corrected, _) = accepted(scan(Some(later)).await);
        assert_eq!(corrected.updated_at_epoch, Some(cutoff));
        std::fs::write(&child, format!("{rewritten}{extra}\n")).unwrap();
        assert!(matches!(
            scan(Some(*record.clone())).await.outcome,
            PreparationOutcome::OutsideWindow
        ));
        // An equal-size replacement must also invalidate the old event.
        std::fs::write(&replacement, rewritten).unwrap();
        std::fs::remove_file(&child).unwrap();
        std::fs::rename(replacement, child).unwrap();
        assert!(matches!(
            scan(Some(*record)).await.outcome,
            PreparationOutcome::OutsideWindow
        ));
    }

    #[tokio::test]
    async fn claude_upgrade_checks_the_child_event_before_and_after_growth() {
        use std::io::{Seek, SeekFrom, Write};
        let fixture = Fixture::new();
        let SessionSource::File(parent) = &fixture.log.source else {
            unreachable!()
        };
        let directory = parent.parent().unwrap().join(SESSION_ID).join("subagents");
        std::fs::create_dir_all(&directory).unwrap();
        let child = directory.join("agent-child.jsonl");
        let padding = json!({"type":"permission-mode","padding":"x".repeat(300_000)});
        let mut file = std::fs::File::create(&child).unwrap();
        writeln!(file, "{padding}").unwrap();
        let offset = file.stream_position().unwrap();
        writeln!(
            file,
            r#"{{"type":"assistant","timestamp":"2026-08-01T10:02:00Z"}}"#
        )
        .unwrap();
        drop(file);
        let cutoff = event_epoch() + 60;
        let scan = |previous| {
            prepare_description(
                fixture.log.clone(),
                fixture.home(),
                HashSet::new(),
                previous,
                Some(cutoff),
            )
        };
        let (first, _) = accepted(scan(None).await);
        assert_eq!(first.updated_at_epoch, Some(cutoff));
        let mut legacy = *first;
        legacy.activity_cursor = activity_cursor(
            parent,
            std::fs::metadata(parent).unwrap().len(),
            &[(
                child.clone(),
                Some(std::fs::metadata(&child).unwrap().len()),
            )],
        );
        let append = || {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&child)
                .unwrap();
            writeln!(file, "{padding}").unwrap();
        };
        append();
        let (upgraded, changed) = accepted(scan(Some(legacy.clone())).await);
        assert!(changed);
        assert_eq!(upgraded.updated_at_epoch, Some(cutoff));
        append();
        let (next, changed) = accepted(scan(Some(*upgraded)).await);
        assert!(changed);
        assert_eq!(next.updated_at_epoch, Some(cutoff));

        // Rewrite the middle in place, then grow the file.
        let rewrite = |time: &str| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&child)
                .unwrap();
            file.seek(SeekFrom::Start(offset)).unwrap();
            writeln!(
                file,
                r#"{{"type":"assistant","timestamp":"2026-08-01T{time}Z"}}"#
            )
            .unwrap();
            drop(file);
            append();
        };
        rewrite("10:03:00");
        for previous in [legacy.clone(), *next.clone()] {
            let (rewritten, _) = accepted(scan(Some(previous)).await);
            assert_eq!(rewritten.updated_at_epoch, Some(cutoff + 60));
        }
        rewrite("10:00:00");
        for previous in [legacy, *next.clone()] {
            assert!(matches!(
                scan(Some(previous)).await.outcome,
                PreparationOutcome::OutsideWindow
            ));
        }
        std::fs::remove_file(child).unwrap();
        assert!(matches!(
            scan(Some(*next)).await.outcome,
            PreparationOutcome::OutsideWindow
        ));
    }

    #[tokio::test]
    async fn claude_recovery_checks_later_events_and_workers_before_reusing_the_timestamp() {
        let fixture = Fixture::new();
        let SessionSource::File(parent) = &fixture.log.source else {
            unreachable!()
        };
        let directory = parent.parent().unwrap().join(SESSION_ID).join("subagents");
        std::fs::create_dir_all(&directory).unwrap();
        let first = directory.join("agent-a.jsonl");
        let second = directory.join("agent-b.jsonl");
        let event = |minute| {
            format!(
                "{}\n",
                json!({"type":"assistant","timestamp":format!("2026-08-01T10:{minute:02}:00Z")})
            )
        };
        let padding = json!({"type":"permission-mode","padding":"x".repeat(300_000)});
        let scan = |previous| {
            prepare_description(
                fixture.log.clone(),
                fixture.home(),
                HashSet::new(),
                previous,
                Some(event_epoch() + 60),
            )
        };
        std::fs::write(&first, event(2)).unwrap();
        let (original, _) = accepted(scan(None).await);
        // A repeated old event at the tail cannot rule out a later event
        // in the changed prefix. An unchanged scan can reuse the result.
        std::fs::write(
            &first,
            format!("{}{}{padding}\n{}", event(2), event(3), event(2)),
        )
        .unwrap();
        let (rewritten, _) = accepted(scan(Some(*original)).await);
        assert_eq!(rewritten.updated_at_epoch, Some(event_epoch() + 120));

        std::fs::write(&first, format!("{}{padding}\n{padding}\n", event(3))).unwrap();
        std::fs::write(&second, format!("{}{padding}\n", event(4))).unwrap();
        let (family, _) = accepted(scan(Some(*rewritten)).await);
        assert_eq!(family.updated_at_epoch, Some(event_epoch() + 180));
        let (reused, changed) = accepted(scan(Some(*family)).await);
        assert!(!changed);
        assert_eq!(reused.updated_at_epoch, Some(event_epoch() + 180));

        std::fs::write(&first, event(4)).unwrap();
        std::fs::write(&second, format!("{}{padding}\n", event(5))).unwrap();
        let (visible, _) = accepted(scan(Some(*reused)).await);
        assert_eq!(visible.updated_at_epoch, Some(event_epoch() + 240));

        std::fs::write(&first, event(6)).unwrap();
        std::fs::write(&second, format!("{}{padding}\n", event(7))).unwrap();
        let (newer, _) = accepted(scan(Some(*visible)).await);
        assert_eq!(newer.updated_at_epoch, Some(event_epoch() + 360));
    }

    #[tokio::test]
    async fn claude_parent_with_a_newer_visible_event_skips_recovery() {
        let fixture = Fixture::new();
        let SessionSource::File(parent) = &fixture.log.source else {
            unreachable!()
        };
        let DescribeOutcome::Session(previous) =
            describe_one(fixture.log.clone(), &fixture.home(), None).await
        else {
            panic!("expected a Claude session");
        };
        fixture.write_events(&[
            fixture.user_event(),
            json!({"type":"permission-mode","padding":"x".repeat(300_000)}),
            json!({"type":"assistant","timestamp":"2026-08-01T10:02:00Z"}),
        ]);
        let tail = session_source_tail(&fixture.log.source).await.unwrap();
        let visible = scanner::max_activity_event_epoch(&tail, AgentKind::Claude);
        assert_eq!(visible, Some(event_epoch() + 60));
        assert_eq!(
            source_read::recover_family_activity(
                Some((parent, visible)),
                &[],
                AgentKind::Claude,
                &previous,
                None,
                visible,
                ""
            )
            .await,
            Ok(None)
        );
    }

    #[tokio::test]
    async fn production_preparation_includes_child_activity_in_the_cutoff() {
        let fixture = Fixture::new();
        git_command(&fixture.cwd, &["init", "-q"]);
        let SessionSource::File(parent) = &fixture.log.source else {
            panic!("fixture has a file source");
        };
        let children = parent.parent().unwrap().join(SESSION_ID).join("subagents");
        std::fs::create_dir_all(&children).expect("create subagent folder");
        std::fs::write(
            children.join("agent-child.jsonl"),
            concat!(
                r#"{"type":"assistant","timestamp":"2026-08-01T10:02:00Z"}"#,
                "\n",
            ),
        )
        .expect("write child transcript");

        let prepared = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            Some(event_epoch() + 60),
        )
        .await;
        let (record, _) = accepted(prepared);
        assert_eq!(record.updated_at_epoch, Some(event_epoch() + 60));
        assert_eq!(record.subagent_count, 1);
    }

    #[tokio::test]
    async fn production_preparation_rechecks_ignored_cwd_for_an_unchanged_record() {
        let fixture = Fixture::new();
        git_command(&fixture.cwd, &["init", "-q"]);
        let initial = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            None,
        )
        .await;
        let previous = *accepted(initial).0;
        let ignored = HashSet::from([fixture.cwd.to_string_lossy().into_owned()]);
        let prepared = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            ignored,
            Some(previous.clone()),
            None,
        )
        .await;
        assert_rejected(&prepared);
        assert_eq!(prepared.previous, Some(previous));
        assert_eq!(
            prepared.gate,
            GateCounts {
                ignored: 1,
                ..GateCounts::default()
            }
        );
    }

    #[tokio::test]
    async fn production_preparation_keeps_non_git_and_missing_folders() {
        let fixture = Fixture::new();
        for exists in [true, false] {
            if !exists {
                std::fs::remove_dir(&fixture.cwd).unwrap();
            }
            let prepared = prepare_description(
                fixture.log.clone(),
                fixture.home(),
                HashSet::new(),
                None,
                None,
            )
            .await;
            let (record, _) = accepted(prepared);
            assert_eq!(record.cwd.as_deref(), fixture.cwd.to_str());
            assert!(record.project_root.is_none());
        }
    }

    #[tokio::test]
    async fn production_preparation_rejects_subagents_but_keeps_sessions_without_cwd() {
        let fixture = Fixture::new();
        git_command(&fixture.cwd, &["init", "-q"]);
        let mut sidechain = fixture.user_event();
        sidechain["isSidechain"] = json!(true);
        fixture.write_events(&[sidechain]);
        let subagent = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            None,
        )
        .await;
        assert_rejected(&subagent);
        assert_eq!(
            subagent.gate,
            GateCounts {
                subagent: 1,
                ..GateCounts::default()
            }
        );

        let mut missing_cwd = fixture.user_event();
        missing_cwd.as_object_mut().unwrap().remove("cwd");
        fixture.write_events(&[missing_cwd]);
        let missing = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            None,
        )
        .await;
        let (record, _) = accepted(missing);
        assert!(record.cwd.is_none());
        assert!(record.project_root.is_none());
    }

    #[tokio::test]
    async fn production_preparation_infers_and_checks_a_repository_below_cwd() {
        let fixture = Fixture::new();
        let repository = fixture.cwd.join("app");
        std::fs::create_dir(&repository).expect("create nested repository");
        git_command(&repository, &["init", "-q"]);
        fixture.write_events(&[
            fixture.user_event(),
            json!({"input": {"file_path": repository.join("README.md")}}),
        ]);
        let prepared = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            None,
        )
        .await;
        let (record, changed) = accepted(prepared);
        assert!(changed);
        assert_eq!(record.cwd.as_deref(), fixture.cwd.to_str());
        assert_eq!(record.project_root.as_deref(), repository.to_str());

        let ignored = HashSet::from([repository.to_string_lossy().into_owned()]);
        let excluded =
            prepare_description(fixture.log.clone(), fixture.home(), ignored, None, None).await;
        assert_rejected(&excluded);
        assert_eq!(
            excluded.gate,
            GateCounts {
                ignored: 1,
                ..GateCounts::default()
            }
        );
    }

    #[tokio::test]
    async fn production_preparation_checks_the_main_repository_for_linked_worktrees() {
        let fixture = Fixture::new();
        git_command(&fixture.cwd, &["init", "-q"]);
        git_command(
            &fixture.cwd,
            &[
                "-c",
                "user.name=Synthetic Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "fixture",
            ],
        );
        let worktree = fixture.home().join("linked-worktree");
        git_command(
            &fixture.cwd,
            &["worktree", "add", "--detach", worktree.to_str().unwrap()],
        );
        let mut event = fixture.user_event();
        event["cwd"] = json!(worktree);
        fixture.write_events(&[event]);
        let included = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            None,
        )
        .await;
        let (record, _) = accepted(included);
        assert_eq!(record.cwd.as_deref(), worktree.to_str());
        assert_eq!(record.project_root.as_deref(), fixture.cwd.to_str());

        let ignored = HashSet::from([fixture.cwd.to_string_lossy().into_owned()]);
        let excluded =
            prepare_description(fixture.log.clone(), fixture.home(), ignored, None, None).await;
        assert_rejected(&excluded);
        assert_eq!(
            excluded.gate,
            GateCounts {
                ignored: 1,
                ..GateCounts::default()
            }
        );
    }

    #[tokio::test]
    async fn production_preparation_keeps_unknown_activity_and_skips_empty_identity() {
        let fixture = Fixture::new();
        git_command(&fixture.cwd, &["init", "-q"]);
        let mut log = fixture.log.clone();
        log.source = SessionSource::Inline {
            label: SESSION_ID.into(),
            content: format!("{}\n", fixture.user_event()),
            source_format: None,
        };
        let prepared =
            prepare_description(log, fixture.home(), HashSet::new(), None, Some(i64::MAX)).await;
        assert!(matches!(
            prepared.outcome,
            PreparationOutcome::Accepted { .. }
        ));

        let mut log = fixture.log.clone();
        log.source = SessionSource::Inline {
            label: String::new(),
            content: String::new(),
            source_format: None,
        };
        let skipped = prepare_description(log, fixture.home(), HashSet::new(), None, None).await;
        assert!(matches!(skipped.outcome, PreparationOutcome::Skipped));
        assert_eq!(skipped.gate, GateCounts::default());
    }
}
