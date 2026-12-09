use super::*;
use std::fs;

fn count(policy: &AccessPolicy, folder: &Folder) -> WorktreeCount {
    super::count(policy, folder, Instant::now() + CHECK_TIME)
}

struct Fixture {
    _temp: tempfile::TempDir,
    policy: AccessPolicy,
    home: PathBuf,
    main: Folder,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let main = home.join("main");
        fs::create_dir(&main).unwrap();
        git(&main, &["init", "--quiet"]);
        git(
            &main,
            &[
                "-c",
                "user.name=Catalog test",
                "-c",
                "user.email=catalog@example.test",
                "commit",
                "--allow-empty",
                "-m",
                "first commit",
            ],
        );
        let policy = AccessPolicy {
            home: Some(home.clone()),
            granted_dirs: Default::default(),
        };
        let main = folder(&policy, &main);
        Self {
            _temp: temp,
            policy,
            home,
            main,
        }
    }

    fn add_worktree(&self, name: &str) -> PathBuf {
        let path = self.home.join(name);
        git(
            &self.main.path,
            &["worktree", "add", "--detach", path.to_str().unwrap()],
        );
        path
    }
}

fn folder(policy: &AccessPolicy, path: &Path) -> Folder {
    policy.inspect_directory(path).unwrap().0
}

fn git(directory: &Path, args: &[&str]) {
    let result = std::process::Command::new("git")
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn counts_live_linked_worktrees_and_excludes_stale_registrations_and_other_clones() {
    let fixture = Fixture::new();
    for index in 0..6 {
        let path = fixture.add_worktree(&format!("stale-{index}"));
        fs::remove_dir_all(&path).unwrap();
    }
    assert_eq!(
        count(&fixture.policy, &fixture.main),
        WorktreeCount::Exact(0)
    );
    let live = fixture.add_worktree("live tree");
    let clone = fixture.home.join("stale-0");
    git(
        &fixture.home,
        &[
            "clone",
            fixture.main.path.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let copied_marker = fixture.home.join("copied-marker");
    fs::create_dir(&copied_marker).unwrap();
    fs::copy(live.join(".git"), copied_marker.join(".git")).unwrap();

    assert_eq!(
        count(&fixture.policy, &fixture.main),
        WorktreeCount::Exact(1)
    );
    assert_eq!(
        count(&fixture.policy, &folder(&fixture.policy, &live)),
        WorktreeCount::Exact(1)
    );
    assert_eq!(
        count(&fixture.policy, &folder(&fixture.policy, &clone)),
        WorktreeCount::Exact(0)
    );
    assert_eq!(
        count(&fixture.policy, &folder(&fixture.policy, &copied_marker)),
        WorktreeCount::Unavailable
    );
    assert!(fixture.main.path.join(".git/worktrees/stale-5").is_dir());
}

#[test]
fn unfinished_and_malformed_worktree_checks_are_not_zero() {
    let fixture = Fixture::new();
    assert_eq!(
        check(
            &fixture.policy,
            &fixture.main,
            Instant::now(),
            MAX_REGISTRATIONS
        ),
        Err(WorktreeCount::Incomplete)
    );
    let registrations = fixture.main.path.join(".git/worktrees");
    fs::write(&registrations, "").unwrap();
    assert_eq!(
        count(&fixture.policy, &fixture.main),
        WorktreeCount::Unavailable
    );
}

#[test]
fn worktree_registration_limit_never_returns_zero_for_a_partial_check() {
    let fixture = Fixture::new();
    let registrations = fixture.main.path.join(".git/worktrees");
    fs::create_dir(&registrations).unwrap();
    for index in 0..3 {
        let name = format!("stale-{index}");
        let registration = registrations.join(&name);
        fs::create_dir(&registration).unwrap();
        fs::write(
            registration.join("gitdir"),
            format!("{}\n", fixture.home.join(name).join(".git").display()),
        )
        .unwrap();
    }
    assert_eq!(
        check(
            &fixture.policy,
            &fixture.main,
            Instant::now() + CHECK_TIME,
            2
        ),
        Err(WorktreeCount::Incomplete)
    );
    assert_eq!(
        count(&fixture.policy, &fixture.main),
        WorktreeCount::Exact(0)
    );
}

#[test]
fn separate_git_directory_without_a_proved_link_is_unavailable() {
    let fixture = Fixture::new();
    let marker = fixture.main.path.join(".git");
    let separate = fixture.home.join("metadata");
    let id = fixture.policy.directory_identity(&marker).unwrap();
    fs::rename(&marker, &separate).unwrap();
    assert_eq!(
        recheck_common(&fixture.policy, &marker, &id),
        Err(WorktreeCount::Unavailable)
    );
    fs::write(&marker, format!("gitdir: {}\n", separate.display())).unwrap();
    assert_eq!(
        count(&fixture.policy, &fixture.main),
        WorktreeCount::Unavailable
    );
}

#[cfg(target_os = "macos")]
#[test]
fn denied_worktree_access_is_unknown_until_recovery() {
    let mut fixture = Fixture::new();
    fs::create_dir(fixture.home.join("Documents")).unwrap();
    fixture.add_worktree("Documents/protected");
    assert_eq!(
        count(&fixture.policy, &fixture.main),
        WorktreeCount::Unavailable
    );
    fixture.policy.granted_dirs.insert("Documents".into());
    assert_eq!(
        count(&fixture.policy, &fixture.main),
        WorktreeCount::Exact(1)
    );
}
