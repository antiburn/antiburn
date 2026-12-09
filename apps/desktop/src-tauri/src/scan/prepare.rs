use std::collections::HashSet;

use super::*;
use crate::consent::{git_project_access, guarded_main_repo_root, project_path_access};
use crate::store::RepositoryPolicySnapshot;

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
    },
    ProjectDeferred {
        record: Box<SessionRecord>,
        changed: bool,
        path: PathBuf,
        access: ProjectAccessDecision,
    },
    Rejected(SessionKey),
    OutsideWindow,
    Deferred(String),
    Skipped,
}

pub(super) struct PreparationPolicy<'a> {
    pub(super) store: &'a Store,
    pub(super) repository: &'a RepositoryPolicySnapshot,
    pub(super) include_non_repo_folders: bool,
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
    include_non_repo_folders: bool,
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
            include_non_repo_folders,
            non_repository_cwds: None,
        },
        None,
    )
    .await
}

pub(super) async fn prepare_description_with_read(
    description: DescriptionLog,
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
        let children = subagent_children_for(&log).await;
        let (updated_at_epoch, activity_source, activity_cursor) = semantic_activity_for_log(
            &log,
            previous.as_ref(),
            &children,
            description
                .read
                .as_ref()
                .and_then(|read| read.content.as_deref()),
        )
        .await;
        if activity_source != "unknown" && updated_at_epoch.is_some_and(|at| at < cutoff) {
            return PreparedDescription {
                log,
                previous,
                outcome: PreparationOutcome::OutsideWindow,
                gate,
            };
        }
        Some(CandidateActivity {
            updated_at_epoch,
            activity_source,
            activity_cursor,
        })
    } else {
        None
    };
    #[cfg(test)]
    if let Some(hooks) = &hooks {
        hooks.wait(&log, PreparationStage::Title).await;
    }
    let indexed_title = if description.admission_revision.is_none() {
        indexed_title_for_candidate(&log, &description.key.session_id).await
    } else {
        None
    };
    let (_, described, changed) = describe_candidate_with_read(
        description,
        home,
        previous.clone(),
        activity,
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

async fn indexed_title_for_candidate(log: &SessionLog, session_id: &str) -> Option<ResolvedTitle> {
    if !should_batch_indexed_title(log) {
        return None;
    }
    Explorers::DISK
        .get(&log.agent_type)
        .indexed_session_title(session_id)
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
    if record.cwd.is_none()
        && record.source_kind == "file"
        && record.key.agent == AgentKind::Claude.slug()
    {
        match scanner::resolve_claude_project_cwd_with_policy(
            std::path::Path::new(&record.source_label),
            &AgentKind::Claude,
            &path_access,
        )
        .await
        {
            Ok(Some(cwd)) => {
                record.cwd = Some(cwd.to_string_lossy().into_owned());
                changed = true;
            }
            Ok(None) => {}
            Err((project, access)) => {
                return defer_project(record, changed, previous, project, access, ignored, gate);
            }
        }
    }
    let Some(cwd) = record.cwd.clone() else {
        gate.missing_cwd += 1;
        return PreparationOutcome::Rejected(record.key);
    };
    if repositories::project_path_is_ignored(ignored, &cwd) {
        gate.ignored += 1;
        return PreparationOutcome::Rejected(record.key);
    }
    let admission = guarded_repo_admission(
        &record,
        &cwd,
        policy.include_non_repo_folders,
        &git_access,
        &path_access,
        policy
            .non_repository_cwds
            .filter(|_| record.key.environment_key == "native"),
    )
    .await;
    let root = match admission {
        RepoAdmission::DeferredProject(path, access) => {
            return defer_project(record, changed, previous, path, access, ignored, gate);
        }
        admission => match apply_prepared_admission(admission, &mut record, &mut changed, gate) {
            ControlFlow::Continue(root) => root,
            ControlFlow::Break(outcome) => return outcome,
        },
    };
    if let Some(root) = root {
        let root = match guarded_main_repo_root(&root, &git_access, &path_access).await {
            Ok(root) => root,
            Err((path, access)) => {
                return defer_project(record, changed, previous, path, access, ignored, gate);
            }
        };
        if repositories::project_path_is_ignored(ignored, &root.to_string_lossy())
            || record
                .cwd
                .as_deref()
                .is_some_and(|cwd| repositories::project_path_is_ignored(ignored, cwd))
        {
            gate.ignored += 1;
            return PreparationOutcome::Rejected(record.key);
        }
    }
    PreparationOutcome::Accepted { record, changed }
}

fn defer_project(
    mut record: Box<SessionRecord>,
    changed: bool,
    previous: Option<&SessionRecord>,
    path: PathBuf,
    access: ProjectAccessDecision,
    ignored: &HashSet<String>,
    gate: &mut GateCounts,
) -> PreparationOutcome {
    let previous_cwd = previous.and_then(|record| record.cwd.as_deref());
    if repositories::project_path_is_ignored(ignored, &path.to_string_lossy())
        || previous_cwd.is_some_and(|cwd| repositories::project_path_is_ignored(ignored, cwd))
    {
        gate.ignored += 1;
        return PreparationOutcome::Rejected(record.key);
    }
    if let Some(cwd) = previous_cwd {
        record.cwd = Some(cwd.to_owned());
    }
    PreparationOutcome::ProjectDeferred {
        record,
        changed,
        path,
        access,
    }
}

fn apply_prepared_admission(
    admission: RepoAdmission,
    record: &mut SessionRecord,
    changed: &mut bool,
    gate: &mut GateCounts,
) -> ControlFlow<PreparationOutcome, Option<PathBuf>> {
    let mut rejected = Vec::new();
    let mut git_hold = GitHold::default();
    match apply_repo_admission(
        admission,
        record,
        changed,
        gate,
        &mut rejected,
        &mut git_hold,
    ) {
        ControlFlow::Continue(root) => ControlFlow::Continue(root),
        ControlFlow::Break(()) => ControlFlow::Break(match git_hold.error {
            Some(error) => PreparationOutcome::Deferred(error),
            None => PreparationOutcome::Rejected(
                rejected
                    .pop()
                    .expect("repository rejection supplies a session key"),
            ),
        }),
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
            PreparationOutcome::Accepted { record, changed } => (record, changed),
            outcome => panic!("expected an accepted session, got {outcome:?}"),
        }
    }

    fn assert_rejected(prepared: &PreparedDescription) {
        assert!(
            matches!(
                &prepared.outcome,
                PreparationOutcome::Rejected(key)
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
            false,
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
            false,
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

        let admission =
            guarded_repo_admission(&record, cwd, true, &allow, &allow, Some(&cwds)).await;
        assert!(matches!(admission, RepoAdmission::Folder));
        assert!(cwds.lock().unwrap().contains(&fixture.cwd));
        let blocked = guarded_repo_admission(&record, cwd, true, &deny, &allow, Some(&cwds)).await;
        assert!(matches!(blocked, RepoAdmission::DeferredProject(_, _)));

        git_command(&fixture.cwd, &["init", "-q"]);
        let next_pass = NonRepositoryCwds::default();
        let admission =
            guarded_repo_admission(&record, cwd, true, &allow, &allow, Some(&next_pass)).await;
        assert!(matches!(admission, RepoAdmission::Repository(_)));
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
                include_non_repo_folders: false,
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
                include_non_repo_folders: false,
                non_repository_cwds: None,
            },
            &mut GateCounts::default(),
        )
        .await;
        let PreparationOutcome::Accepted {
            record: recovered,
            changed: true,
        } = allowed
        else {
            panic!("expected a recovered cwd after the grant, got {allowed:?}");
        };
        assert_eq!(recovered.cwd.as_deref(), cwd.to_str());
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
            false,
        )
        .await;
        let previous = *accepted(initial).0;
        let outside = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            Some(previous.clone()),
            Some(event_epoch() + 1),
            false,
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
            false,
        )
        .await;
        assert!(matches!(cold.outcome, PreparationOutcome::OutsideWindow));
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
            false,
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
            false,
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
            true,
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
    async fn production_preparation_enforces_the_folder_setting_for_cached_records() {
        let fixture = Fixture::new();
        let excluded = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            None,
            false,
        )
        .await;
        assert_rejected(&excluded);
        assert_eq!(
            excluded.gate,
            GateCounts {
                no_repo: 1,
                ..GateCounts::default()
            }
        );

        let included = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            None,
            true,
        )
        .await;
        assert_eq!(
            included.gate,
            GateCounts {
                folder: 1,
                ..GateCounts::default()
            }
        );
        let previous = *accepted(included).0;
        let excluded_again = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            Some(previous),
            None,
            false,
        )
        .await;
        assert_rejected(&excluded_again);
        assert_eq!(excluded_again.gate.no_repo, 1);
    }

    #[tokio::test]
    async fn production_preparation_rejects_subagents_and_missing_cwd() {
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
            true,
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
            true,
        )
        .await;
        assert_rejected(&missing);
        assert_eq!(
            missing.gate,
            GateCounts {
                missing_cwd: 1,
                ..GateCounts::default()
            }
        );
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
            false,
        )
        .await;
        let (record, changed) = accepted(prepared);
        assert!(changed);
        assert_eq!(record.cwd.as_deref(), repository.to_str());

        let ignored = HashSet::from([repository.to_string_lossy().into_owned()]);
        let excluded = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            ignored,
            None,
            None,
            true,
        )
        .await;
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
            false,
        )
        .await;
        let (record, _) = accepted(included);
        assert_eq!(record.cwd.as_deref(), worktree.to_str());

        let ignored = HashSet::from([fixture.cwd.to_string_lossy().into_owned()]);
        let excluded = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            ignored,
            None,
            None,
            false,
        )
        .await;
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
        let prepared = prepare_description(
            log,
            fixture.home(),
            HashSet::new(),
            None,
            Some(i64::MAX),
            false,
        )
        .await;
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
        let skipped =
            prepare_description(log, fixture.home(), HashSet::new(), None, None, false).await;
        assert!(matches!(skipped.outcome, PreparationOutcome::Skipped));
        assert_eq!(skipped.gate, GateCounts::default());
    }

    #[tokio::test]
    async fn a_git_outage_defers_a_prepared_record_without_rejecting_it() {
        let fixture = Fixture::new();
        git_command(&fixture.cwd, &["init", "-q"]);
        let prepared = prepare_description(
            fixture.log.clone(),
            fixture.home(),
            HashSet::new(),
            None,
            None,
            false,
        )
        .await;
        let (mut record, mut changed) = accepted(prepared);
        let mut gate = GateCounts::default();
        let result = apply_prepared_admission(
            RepoAdmission::GitUnavailable("synthetic Git outage".into()),
            &mut record,
            &mut changed,
            &mut gate,
        );
        assert!(matches!(result,
            ControlFlow::Break(PreparationOutcome::Deferred(error)) if error == "synthetic Git outage"
        ));
        assert_eq!(gate, GateCounts::default());
    }
}
