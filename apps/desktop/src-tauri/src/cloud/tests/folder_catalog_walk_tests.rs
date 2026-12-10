use super::*;
use std::fs;

#[test]
fn pages_keep_direct_child_rows_and_discovery_order() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let policy = AccessPolicy::new(Some(home.clone()), Default::default());
    let work = home.join("dev");
    for index in 0..20 {
        let git = work.join(format!("project-{index}/.git"));
        fs::create_dir_all(git.join("refs")).unwrap();
        fs::create_dir(git.join("objects")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    }
    let mut walk = Walk::new(
        FolderRoots {
            home: Some(home),
            ..Default::default()
        },
        [],
    );
    let no_time = walk.advance(&policy, 4, Duration::ZERO);
    assert_eq!(no_time.status, CatalogStatus::More);
    assert_eq!(walk.visits, 0);
    let mut visited = HashSet::new();
    let mut suggested = Vec::new();
    let mut status = CatalogStatus::More;
    for _ in 0..64 {
        let page = walk.advance(&policy, 1, Duration::from_secs(1));
        assert!(walk.directories.len() <= GHQ_DEPTH);
        suggested.extend(page.suggestion_ids);
        for row in page.folders {
            if row.path != work {
                assert_eq!(row.parent_id.as_ref(), suggested.first());
            }
            assert!(visited.insert(row.path));
        }
        status = page.status;
        if status != CatalogStatus::More {
            break;
        }
    }
    assert_eq!(status, CatalogStatus::Complete);
    assert!(visited.contains(&work));
    assert_eq!(visited.len(), 21);
    assert_eq!(suggested.len(), 1);
}

#[test]
fn exhausted_visit_limit_releases_directory_handles_and_stays_limited() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let policy = AccessPolicy::new(Some(home.clone()), Default::default());
    fs::create_dir(home.join("dev")).unwrap();
    let mut walk = Walk::new(
        FolderRoots {
            home: Some(home),
            ..Default::default()
        },
        [],
    );
    walk.advance(&policy, 1, Duration::from_secs(1));
    assert_eq!(walk.directories.len(), 1);
    walk.visits = MAX_VISITS;
    let limited = walk.advance(&policy, 1, Duration::from_secs(1));
    assert_eq!(limited.status, CatalogStatus::Limited);
    assert!(walk.directories.is_empty());
    assert_eq!(
        walk.advance(&policy, 1, Duration::from_secs(1)).status,
        CatalogStatus::Limited
    );
}

#[test]
fn invalid_recorded_seed_makes_the_crawl_incomplete() {
    let policy = AccessPolicy::new(None, Default::default());
    let mut walk = Walk::new(FolderRoots::default(), [PathBuf::from("relative")]);
    let page = walk.advance(&policy, 1, Duration::from_secs(1));
    assert_eq!(page.status, CatalogStatus::Incomplete);
    assert!(page.folders.is_empty());
}

#[test]
fn visit_limit_does_not_hide_a_gap() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let policy = AccessPolicy::new(Some(home.clone()), Default::default());
    let mut walk = Walk::new(
        FolderRoots {
            home: Some(home),
            ..Default::default()
        },
        [PathBuf::from("relative")],
    );
    walk.visits = MAX_VISITS;
    let page = walk.advance(&policy, 1, Duration::from_secs(1));
    assert_eq!(page.status, CatalogStatus::Incomplete);
    assert!(!walk.has_work());
}

#[test]
fn recheck_can_find_a_parent_after_its_recorded_hint_disappears() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let policy = AccessPolicy::new(Some(home.clone()), Default::default());
    let team = home.join("custom/team");
    let git = team.join("repo/.git");
    fs::create_dir_all(git.join("refs")).unwrap();
    fs::create_dir(git.join("objects")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let roots = FolderRoots {
        home: Some(home),
        ..Default::default()
    };
    let mut walk = Walk::new(roots.clone(), []);
    walk.recheck_parents(vec![team.clone()]);
    let page = walk.advance(&policy, 100, Duration::from_secs(1));
    assert_eq!(page.status, CatalogStatus::Complete);
    assert_eq!(page.suggestion_ids.len(), 1);
    assert_eq!(page.folders[0].path, team);

    fs::remove_file(git.join("HEAD")).unwrap();
    let mut walk = Walk::new(roots.clone(), []);
    walk.recheck_parents(vec![team.clone()]);
    let page = walk.advance(&policy, 100, Duration::from_secs(1));
    assert_eq!(page.status, CatalogStatus::Complete);
    assert!(page.suggestion_ids.is_empty());
    assert!(page.checked_parents.contains(&team));

    fs::rename(team.join("repo"), team.with_file_name("previous-repo")).unwrap();
    let mut walk = Walk::new(roots, [team.join("repo")]);
    walk.recheck_parents(vec![team.clone()]);
    let page = walk.advance(&policy, 100, Duration::from_secs(1));
    assert_eq!(page.status, CatalogStatus::Complete);
    assert!(page.folders.is_empty());
    assert!(page.checked_parents.contains(&team));
}

#[cfg(target_os = "macos")]
#[test]
fn selecting_an_unprotected_parent_does_not_allow_a_protected_child() {
    let home = PathBuf::from("/Users/example");
    let mut policy = AccessPolicy::new(Some(home.clone()), Default::default());
    let relocated = home.join("dev/Secure");
    policy
        .protected_roots
        .push(("Documents", relocated.clone()));
    policy.selected = Some(home.clone());
    for path in [
        home.join("Desktop/checkout/.git"),
        relocated.join("repo/.git"),
    ] {
        assert!(matches!(
            policy.lexical_check(&path),
            Err(FolderAccess::RequiresGrant(_))
        ));
    }
    policy.selected = Some(relocated.clone());
    assert_eq!(policy.lexical_check(&relocated.join("repo/.git")), Ok(()));
    assert_eq!(
        policy.lexical_check(&home.join("dev/secure/other/.git")),
        Err(FolderAccess::RequiresGrant("Documents".into()))
    );
}

#[tokio::test(start_paused = true)]
async fn a_slot_timeout_preserves_the_continuation_for_a_late_retry() {
    use super::super::{FolderCatalog, PAGE_TIME, STALL_TIME};
    use tokio::{sync::Semaphore, time::Instant};

    static SLOTS: Semaphore = Semaphore::const_new(1);
    let permit = SLOTS.acquire().await.unwrap();
    let mut catalog = FolderCatalog::new(FolderRoots::default(), []);
    let start = Instant::now();

    let page = catalog.next_page_with_slots(&SLOTS).await.unwrap();
    assert_eq!(page.status, CatalogStatus::More);
    assert!(page.folders.is_empty());
    assert!(start.elapsed() >= PAGE_TIME);
    assert!(catalog.pending.is_none());

    drop(permit);
    tokio::time::advance(STALL_TIME).await;
    let page = catalog.next_page_with_slots(&SLOTS).await.unwrap();
    assert_eq!(page.status, CatalogStatus::Complete);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_worker_ends_the_continuation() {
    use super::super::{FolderCatalog, PendingPage, STALL_TIME};
    use tokio::time::Instant;

    let mut catalog = FolderCatalog::new(FolderRoots::default(), []);
    catalog.walk.take();
    catalog.pending = Some(PendingPage {
        task: tokio::spawn(std::future::pending()),
        progress_deadline: Instant::now() + STALL_TIME,
    });
    assert_eq!(
        catalog.next_page().await.unwrap().status,
        CatalogStatus::More
    );
    tokio::time::advance(STALL_TIME).await;
    assert_eq!(
        catalog.next_page().await.unwrap().status,
        CatalogStatus::Incomplete
    );
    assert!(catalog.pending.is_none());
}

#[tokio::test(start_paused = true)]
async fn a_finished_page_survives_a_late_poll() {
    use super::super::{FolderCatalog, PendingPage, STALL_TIME};
    use tokio::time::Instant;

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let parent = home.join("dev");
    let git = parent.join("project/.git");
    fs::create_dir_all(git.join("refs")).unwrap();
    fs::create_dir(git.join("objects")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let mut catalog = FolderCatalog::new(
        FolderRoots {
            home: Some(home),
            ..Default::default()
        },
        [],
    );
    let mut walk = catalog.walk.take().unwrap();
    let page = walk.advance(&catalog.access, 2, Duration::from_secs(1));
    let (done, finished) = tokio::sync::oneshot::channel();
    catalog.pending = Some(PendingPage {
        task: tokio::spawn(async move {
            done.send(()).unwrap();
            (walk, page, STALL_TIME)
        }),
        progress_deadline: Instant::now() + STALL_TIME,
    });
    finished.await.unwrap();
    tokio::time::advance(STALL_TIME).await;

    let page = catalog.next_page().await.unwrap();
    assert_eq!(page.status, CatalogStatus::More);
    assert_eq!(page.folders[0].path, parent);
    assert!(catalog.pending.is_none());
}
