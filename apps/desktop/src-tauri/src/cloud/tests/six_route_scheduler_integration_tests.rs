//! Run the public synthetic native files through the Desktop worker and HTTP transport.

use super::*;
use antiburn_cloud_capture::CaptureSourceKind;
use std::path::Path;

#[path = "../../../../../../fixtures/cloud/six-routes/materialize.rs"]
mod fixtures;

const PACKAGE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../fixtures/cloud/six-routes/"
);

#[test]
fn six_route_fixtures_reach_accepted_receipts_through_desktop() {
    let mut fixture = Fixture::new(ALL_FORMATS, 0);
    // A project under Fixture's hidden .tmp directory cannot appear in Settings.
    let project_directory = tempfile::Builder::new()
        .prefix("sync-project-")
        .tempdir()
        .unwrap();
    let project = project_directory.path().canonicalize().unwrap();
    let mut roots: Vec<_> = [
        CaptureSourceKind::ClaudeJsonl,
        CaptureSourceKind::CodexJsonl,
        CaptureSourceKind::PiJsonl,
        CaptureSourceKind::OpenCodeSqliteV2,
        CaptureSourceKind::CursorIdeComposer,
        CaptureSourceKind::CursorCliAgentJsonl,
    ]
    .into_iter()
    .map(|kind| {
        let path = fixtures::materialize(Path::new(PACKAGE), &fixture.root, &project, kind);
        SourceSelection {
            source_kind: kind.into(),
            path: path.to_str().unwrap().into(),
        }
    })
    .collect();
    let cursor_desktop =
        fixtures::materialize_cursor_desktop(Path::new(PACKAGE), &fixture.root, &project);
    roots.push(SourceSelection {
        source_kind: SourceKind::CursorIdeComposer,
        path: cursor_desktop.to_str().unwrap().into(),
    });
    roots.sort();
    let projects: Vec<_> = roots
        .iter()
        .map(|root| ProjectSelection {
            source_kind: root.source_kind,
            source_path: root.path.clone(),
            project_path: project.to_str().unwrap().into(),
        })
        .collect();
    fixture.policy = fixture
        .store
        .save_cloud_sync_policy(
            "account",
            "personal",
            &fixture.service.origin,
            &roots,
            &projects,
            &BTreeMap::new(),
        )
        .unwrap();
    let opencode = fixture
        .policy
        .roots
        .iter()
        .find(|root| root.source_kind == SourceKind::OpenCodeSqliteV2)
        .unwrap();
    let opencode_scope = opencode.source_scope_id.clone();
    let database = rusqlite::Connection::open(&opencode.path).unwrap();
    database
        .execute_batch("ALTER TABLE blob_v2 ADD COLUMN unsupported_payload BLOB")
        .unwrap();

    fixture.schedule_backfill();
    let run_until_accepted = |fixture: &mut Fixture, expected| {
        for _ in 0..100 {
            fixture.runner.next_integrity_poll = None;
            fixture.turn();
            if fixture
                .store
                .cloud_sync_outcome_counts("account", "personal", &fixture.service.origin)
                .unwrap()
                .0
                == expected
            {
                return;
            }
        }
        panic!("Desktop did not accept {expected} sessions");
    };
    run_until_accepted(&mut fixture, 7);
    assert!(fixture.runner.discovery_blocked);
    assert!(
        fixture
            .service
            .reserve_identities
            .lock()
            .unwrap()
            .iter()
            .all(|id| id.source_id.split_once('/').unwrap().0 != opencode_scope)
    );

    // Restore the supported schema, then restart with the same consent and receipts.
    database
        .execute_batch("ALTER TABLE blob_v2 DROP COLUMN unsupported_payload")
        .unwrap();
    drop(database);
    fixture.restart_scheduler();
    run_until_accepted(&mut fixture, 8);

    let ids = fixture.service.reserve_identities.lock().unwrap();
    assert_eq!(ids.len(), 8);
    assert!(ids.iter().any(|identity| {
        identity.source_id.rsplit_once('/').unwrap().1 == fixtures::CURSOR_DESKTOP_SESSION_ID
    }));
    for root in &fixture.policy.roots {
        let expected = if root.source_kind == SourceKind::ClaudeJsonl {
            2
        } else {
            1
        };
        assert_eq!(
            ids.iter()
                .filter(|id| id.source_id.split_once('/').unwrap().0 == root.source_scope_id)
                .count(),
            expected,
            "{:?}",
            root.source_kind
        );
    }
}
