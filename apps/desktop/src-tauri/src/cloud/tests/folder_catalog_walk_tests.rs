use super::*;
use std::fs;

fn fixture() -> (tempfile::TempDir, AccessPolicy) {
    let temp = tempfile::tempdir().unwrap();
    let home = Some(temp.path().canonicalize().unwrap());
    let access = AccessPolicy::background(home, Default::default());
    (temp, access)
}

#[test]
fn one_visit_pages_resume_a_directory_without_reopening_at_its_first_entry() {
    let (_temp, policy) = fixture();
    let home = policy.home.as_ref().unwrap();
    let work = home.join("dev");
    let paths: BTreeSet<_> = (0..20)
        .map(|index| {
            let dir = work.join(format!("project-{index}"));
            fs::create_dir_all(&dir).unwrap();
            dir
        })
        .collect();
    let mut walk = Walk::new(
        FolderRoots {
            home: Some(home.clone()),
            ..FolderRoots::default()
        },
        [],
        [],
    );
    let no_time = walk.advance(&policy, 4, Duration::ZERO);
    assert_eq!(no_time.status, CatalogStatus::More);
    assert!(no_time.folders.is_empty());
    assert_eq!(walk.visits, 0);

    let mut visited = BTreeSet::new();
    let mut status = CatalogStatus::More;
    for _ in 0..64 {
        let page = walk.advance(&policy, 1, Duration::from_secs(1));
        assert!(walk.directories.len() <= MAX_DEPTH);
        for row in page.folders {
            assert!(visited.insert(row.path));
        }
        status = page.status;
        if status != CatalogStatus::More {
            break;
        }
    }
    assert_eq!(status, CatalogStatus::Complete);
    assert!(visited.remove(&work));
    assert_eq!(visited, paths);
}

#[test]
fn later_pages_return_a_changed_child_with_its_new_parent() {
    let (_temp, policy) = fixture();
    let parent = policy.home.as_ref().unwrap().join("app");
    let child = parent.join("src/project");
    fs::create_dir_all(&child).unwrap();
    let mut walk = Walk::new(FolderRoots::default(), [child.clone(), parent.clone()], []);
    let first = walk.advance(&policy, 1, Duration::from_secs(1));
    assert_eq!(first.folders[0].path, child);
    assert_eq!(first.folders[0].parent_id, None);
    let second = walk.advance(&policy, 1, Duration::from_secs(1));
    assert_eq!(second.folders[0].path, parent);
    assert_eq!(second.folders[1].id, first.folders[0].id);
    assert_eq!(
        second.folders[1].parent_id,
        Some(second.folders[0].id.clone())
    );
}

#[test]
fn replacement_between_turns_retires_the_original_ready_row() {
    let (_temp, policy) = fixture();
    let home = policy.home.as_ref().unwrap();
    let selected = home.join("work");
    fs::create_dir(&selected).unwrap();
    let mut walk = Walk::new(FolderRoots::default(), [selected.clone()], []);
    let first = walk.advance(&policy, 1, Duration::from_secs(1));
    assert_eq!(first.folders[0].access, FolderAccess::Ready);

    fs::rename(&selected, home.join("previous")).unwrap();
    fs::create_dir(&selected).unwrap();
    let second = walk.advance(&policy, 1, Duration::from_secs(1));
    assert_eq!(second.status, CatalogStatus::Incomplete);
    assert_eq!(second.removed_ids, [first.folders[0].id.clone()]);
    assert_eq!(second.folders[0].access, FolderAccess::Unavailable);
}

#[test]
fn missing_recorded_seed_retires_the_ready_row_from_an_earlier_page() {
    let (_temp, policy) = fixture();
    let home = policy.home.as_ref().unwrap();
    let path = home.join("work");
    fs::create_dir(&path).unwrap();
    let mut walk = Walk::new(FolderRoots::default(), [path.clone()], [path.clone()]);
    let first = walk.advance(&policy, 1, Duration::from_secs(1));
    assert_eq!(first.folders[0].access, FolderAccess::Ready);

    fs::rename(&path, home.join("previous")).unwrap();
    let second = walk.advance(&policy, 1, Duration::from_secs(1));
    assert_eq!(second.removed_ids, [first.folders[0].id.clone()]);
    assert_eq!(second.folders[0].access, FolderAccess::Missing);
    assert_eq!(
        walk.advance(&policy, 1, Duration::from_secs(1)).status,
        CatalogStatus::Incomplete
    );
}

#[test]
fn invalid_recorded_seed_makes_the_crawl_incomplete() {
    let (_temp, policy) = fixture();
    let mut walk = Walk::new(FolderRoots::default(), [], [PathBuf::from("relative")]);
    let page = walk.advance(&policy, 1, Duration::from_secs(1));
    assert_eq!(page.status, CatalogStatus::Incomplete);
    assert!(page.folders.is_empty());
}

#[test]
fn visit_limit_does_not_hide_a_gap() {
    let (_temp, policy) = fixture();
    let home = policy.home.as_ref().unwrap();
    let mut walk = Walk::new(
        FolderRoots::default(),
        [home.join("missing"), home.clone()],
        [],
    );
    walk.visits = MAX_VISITS - 1;
    let page = walk.advance(&policy, 2, Duration::from_secs(1));
    assert_eq!(page.status, CatalogStatus::Incomplete);
    assert_eq!(page.folders[0].access, FolderAccess::Missing);
    assert!(!walk.has_work());
}

#[test]
fn exhausted_visit_limit_releases_directory_handles_and_stays_limited() {
    let (_temp, policy) = fixture();
    let home = policy.home.as_ref().unwrap();
    let mut walk = Walk::new(FolderRoots::default(), [home.clone()], []);
    walk.advance(&policy, 2, Duration::from_secs(1));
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

#[tokio::test(start_paused = true)]
async fn a_slot_timeout_preserves_the_continuation_for_a_late_retry() {
    use super::super::{FolderCatalog, PAGE_TIME, STALL_TIME};
    use tokio::{sync::Semaphore, time::Instant};

    static SLOTS: Semaphore = Semaphore::const_new(1);
    let permit = SLOTS.acquire().await.unwrap();
    let mut catalog = FolderCatalog::new(FolderRoots::default(), [], [], Default::default());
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

    let mut catalog = FolderCatalog::new(FolderRoots::default(), [], [], Default::default());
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

    let (_temp, policy) = fixture();
    let selected = policy.home.clone().unwrap();
    let mut catalog = FolderCatalog::new(
        FolderRoots::default(),
        [selected.clone()],
        [],
        Default::default(),
    );
    let mut walk = catalog.walk.take().unwrap();
    let page = walk.advance(&policy, 1, Duration::from_secs(1));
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
    assert_eq!(page.folders[0].path, selected);
    assert!(catalog.pending.is_none());
}
