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
    fixture.restart_scheduler();
    fixture.schedule_backfill();
    for _ in 0..100 {
        fixture.runner.next_integrity_poll = None;
        fixture.turn();
        if fixture
            .store
            .cloud_sync_outcome_counts("account", "personal", &fixture.service.origin)
            .unwrap()
            .0
            == 7
        {
            break;
        }
    }
    let accepted = fixture
        .store
        .cloud_sync_outcome_counts("account", "personal", &fixture.service.origin)
        .unwrap()
        .0;
    let ids = fixture.service.reserve_identities.lock().unwrap();
    assert_eq!(accepted, 7, "reserved: {ids:?}");
    assert_eq!(ids.len(), 7);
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
