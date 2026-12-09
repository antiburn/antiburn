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
        Self::with_existing_directory(None)
    }

    fn with_existing_directory(name: Option<&str>) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        if let Some(name) = name {
            fs::create_dir(home.join(name)).unwrap();
        }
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
        let policy = AccessPolicy::new(Some(home.clone()), Default::default());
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

    fn display(&self, folders: &[&Path]) -> BTreeMap<FolderId, CheckoutDisplay> {
        let scan = super::display(
            &self.policy,
            folders
                .iter()
                .map(|path| {
                    let folder = folder(&self.policy, path);
                    CheckoutCandidate {
                        editor_id: folder.id.clone(),
                        directory_id: folder.id,
                        path: folder.path,
                    }
                })
                .collect(),
            Instant::now() + CHECK_TIME,
        );
        assert_eq!(scan.checked, folders.len());
        scan.rows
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
    fs::create_dir(fixture.main.path.join(".git/worktrees/interrupted")).unwrap();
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
fn a_named_checkout_represents_verified_clones_and_counts_their_worktrees_once() {
    let fixture = Fixture::new();
    let origin = "https://github.com/example/repo.git";
    git(&fixture.main.path, &["remote", "add", "origin", origin]);
    let named = fixture.add_worktree("repo");
    let other = fixture.add_worktree("other");
    let stale = fixture.add_worktree("stale");
    fs::remove_dir_all(stale).unwrap();
    let clone = fixture.home.join("clone");
    git(
        &fixture.home,
        &[
            "clone",
            fixture.main.path.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(
        &clone,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:example/repo.git",
        ],
    );
    let clone_worktree = fixture.home.join("clone-worktree");
    git(
        &clone,
        &[
            "worktree",
            "add",
            "--detach",
            clone_worktree.to_str().unwrap(),
        ],
    );

    let display = fixture.display(&[&other, &clone, &fixture.main.path, &named, &clone_worktree]);
    let named_id = folder(&fixture.policy, &named).id;
    assert_eq!(display[&named_id].count, Some(3));
    assert_eq!(display[&named_id].primary_id, None);
    assert!(!display[&named_id].same_origin_as_primary);
    for path in [&fixture.main.path, &other, &clone, &clone_worktree] {
        let id = folder(&fixture.policy, path).id;
        assert_eq!(display[&id].count, Some(3));
        assert_eq!(display[&id].primary_id, Some(named_id.clone()));
        assert!(display[&id].same_origin_as_primary);
    }

    let malformed = clone.join(".git/worktrees/malformed");
    fs::create_dir(&malformed).unwrap();
    fs::write(malformed.join("gitdir"), "").unwrap();
    let display = fixture.display(&[&named, &clone]);
    assert_eq!(display[&named_id].count, None);
    assert_eq!(display[&folder(&fixture.policy, &clone).id].count, None);
}

#[test]
fn a_checkout_without_a_verified_origin_stays_out_of_the_origin_group() {
    let fixture = Fixture::new();
    git(
        &fixture.main.path,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/repo.git",
        ],
    );
    let named = fixture.add_worktree("repo");
    let other = fixture.add_worktree("other");
    let alternative = fixture.add_worktree("alternative");

    for name in ["other", "alternative"] {
        fs::write(
            fixture
                .main
                .path
                .join(format!(".git/worktrees/{name}/config.worktree")),
            "[remote \"origin\"]\nurl = https://github.com/different/repo.git\n",
        )
        .unwrap();
    }
    let display = fixture.display(&[&other, &named, &alternative]);
    let named_id = folder(&fixture.policy, &named).id;
    let other_id = folder(&fixture.policy, &other).id;
    let alternative_id = folder(&fixture.policy, &alternative).id;
    assert_eq!(display[&named_id].primary_id, None);
    let primary = display[&other_id]
        .primary_id
        .as_ref()
        .or(display[&alternative_id].primary_id.as_ref())
        .unwrap();
    assert!(primary == &other_id || primary == &alternative_id);
    assert!(display[primary].primary_id.is_none());
    for id in [other_id, alternative_id] {
        assert!(!display[&id].same_origin_as_primary);
    }
}

#[test]
fn a_repository_name_needs_one_unambiguous_fetch_url() {
    let name = |config: &[u8], worktree_config: Option<&[u8]>| {
        fetch_repository(config, worktree_config).map(|(_, name)| name)
    };
    let legacy = b"[remote.Origin]\nurl = https://github.com/example/repo.git\n";
    assert_eq!(name(legacy, None), Some("repo".into()));
    let quoted = b"[REMOTE \t \"origin\"]\nurl = https://github.com/example/repo.git\n";
    assert_eq!(name(quoted, None), Some("repo".into()));
    let distinct = b"[remote \"Origin\"]\nurl = https://github.com/example/other.git\n";
    assert_eq!(
        name(&[quoted.as_slice(), distinct].concat(), None),
        Some("repo".into())
    );
    assert_eq!(name(&[legacy.as_slice(), quoted].concat(), None), None);
    assert_eq!(name(quoted, Some(legacy)), None);
    let rewrite = b"[url \"https://example.test/\"]\ninsteadOf = https://github.com/\n";
    assert_eq!(name(quoted, Some(rewrite)), None);
    let malformed = b"[remote \"broken]origin\"]\nurl = https://github.com/example/other.git\n";
    assert_eq!(name(&[quoted.as_slice(), malformed].concat(), None), None);
}

#[test]
fn earliest_checkout_represents_the_group_when_no_name_matches() {
    let fixture = Fixture::new();
    git(
        &fixture.main.path,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/repo.git",
        ],
    );
    let oldest = fixture.add_worktree("z-oldest");
    let newest = fixture.add_worktree("a-newest");
    let oldest_id = folder(&fixture.policy, &oldest).id;
    let newest_id = folder(&fixture.policy, &newest).id;
    let created = |path| fixture.policy.directory_identity(path).unwrap().created;
    let (primary, secondary) = if created(&oldest) < created(&newest) {
        (oldest_id, newest_id)
    } else {
        (newest_id, oldest_id)
    };

    // The main checkout is not a catalog row. A linked checkout can represent
    // the group without changing the count or adding a new row.
    let display = fixture.display(&[&newest, &oldest]);
    assert_eq!(display[&primary].count, Some(2));
    assert_eq!(display[&secondary].primary_id, Some(primary.clone()));
    assert!(!display.contains_key(&fixture.main.id));
    let alone = fixture.display(&[&oldest]);
    let checkout = &alone[&folder(&fixture.policy, &oldest).id];
    assert_eq!(checkout.primary_id, None);
    assert_eq!(checkout.count, Some(2));
}

#[test]
fn a_local_checkout_name_does_not_win_without_repository_name_evidence() {
    let fixture = Fixture::with_existing_directory(Some("earlier"));
    let earlier = fixture.add_worktree("earlier");
    let earlier_id = folder(&fixture.policy, &earlier).id;
    let display = fixture.display(&[&fixture.main.path, &earlier]);
    assert_eq!(
        display[&fixture.main.id].primary_id,
        Some(earlier_id.clone())
    );
    assert!(!display[&fixture.main.id].same_origin_as_primary);
    assert_eq!(display[&earlier_id].count, Some(1));
}

#[cfg(unix)]
#[test]
fn copied_and_symlinked_metadata_cannot_supply_grouping_evidence() {
    let fixture = Fixture::new();
    let linked = fixture.add_worktree("linked");
    let copied = fixture.home.join("copied");
    fs::create_dir(&copied).unwrap();
    fs::copy(linked.join(".git"), copied.join(".git")).unwrap();
    let symlinked = fixture.home.join("symlinked");
    fs::create_dir(&symlinked).unwrap();
    std::os::unix::fs::symlink(fixture.main.path.join(".git"), symlinked.join(".git")).unwrap();

    let display = fixture.display(&[&copied, &symlinked, &fixture.main.path, &linked]);
    assert_eq!(display.len(), 2);
    assert_eq!(display[&fixture.main.id].count, Some(1));
    assert_eq!(
        display[&folder(&fixture.policy, &linked).id].primary_id,
        Some(fixture.main.id.clone())
    );
}

#[test]
fn unfinished_and_malformed_worktree_checks_are_not_zero() {
    let fixture = Fixture::new();
    let candidate = CheckoutCandidate {
        editor_id: fixture.main.id.clone(),
        directory_id: fixture.main.id.clone(),
        path: fixture.main.path.clone(),
    };
    let scan = super::display(&fixture.policy, vec![candidate], Instant::now());
    assert_eq!(scan.checked, 0);
    assert!(scan.rows.is_empty());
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
#[tokio::test]
async fn background_worktree_count_stays_unavailable_after_a_grant() {
    use super::super::{FolderCatalog, FolderRoots, inspect_folder_pick};

    let fixture = Fixture::new();
    fs::create_dir(fixture.home.join("Documents")).unwrap();
    let protected = fixture.add_worktree("Documents/protected");
    let roots = FolderRoots {
        home: Some(fixture.home.clone()),
        ..FolderRoots::default()
    };
    let grants = std::collections::HashSet::from(["Documents".to_owned()]);
    let background = AccessPolicy::new(roots.home.clone(), grants);
    assert_eq!(
        count(&background, &fixture.main),
        WorktreeCount::Unavailable
    );
    assert_eq!(
        fixture.display(&[&fixture.main.path])[&fixture.main.id].count,
        None
    );
    let ready = inspect_folder_pick(&protected, &roots).await.folder;
    assert_eq!(ready.access, FolderAccess::Ready);
    let catalog = FolderCatalog::new(roots, []);
    assert_eq!(
        catalog.linked_worktree_count(&fixture.main).await,
        WorktreeCount::Unavailable
    );
    assert_eq!(
        catalog.linked_worktree_count(&ready).await,
        WorktreeCount::Unavailable
    );
}
