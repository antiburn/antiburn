//! Run the public synthetic native files through the Desktop worker and HTTP transport.

use super::*;
use md5::{Digest, Md5};
use std::path::{Path, PathBuf};

fn copy_source(source: &Path, target: &Path, project: &str) {
    if source.is_dir() {
        fs::create_dir_all(target).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            copy_source(&entry.path(), &target.join(entry.file_name()), project);
        }
    } else {
        let data = fs::read_to_string(source)
            .unwrap()
            .replace("__SYNTHETIC_PROJECT__", project);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, data).unwrap();
    }
}

fn seed_database(sql: &Path, db: &Path, project: &str) {
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let sql = fs::read_to_string(sql)
        .unwrap()
        .replace("__SYNTHETIC_PROJECT__", &project.replace('\'', "''"));
    rusqlite::Connection::open(db)
        .unwrap()
        .execute_batch(&sql)
        .unwrap();
}

fn sources(base: &Path, project: &str) -> [(SourceKind, PathBuf); 6] {
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/cloud/six-routes");
    let claude = base.join("claude-project");
    let codex = base.join("codex/sessions");
    let pi = base.join("pi");
    let opencode = base.join("opencode.db");
    let user = base.join("Cursor/User");
    let ide = user.join("workspaceStorage/synthetic-workspace");
    let cursor = base.join(".cursor");
    let key = project.trim_start_matches('/').replace('/', "-");
    let cli = cursor.join(format!("projects/{key}/agent-transcripts"));
    let session = "synthetic-cli-session";
    copy_source(
        &package.join("claude/projects/synthetic-project"),
        &claude,
        project,
    );
    copy_source(&package.join("codex/sessions"), &codex, project);
    copy_source(&package.join("pi"), &pi, project);
    seed_database(&package.join("opencode/opencode.sql"), &opencode, project);
    seed_database(
        &package.join("cursor-ide/workspace.sql"),
        &ide.join("state.vscdb"),
        project,
    );
    seed_database(
        &package.join("cursor-ide/global.sql"),
        &user.join("globalStorage/state.vscdb"),
        project,
    );
    copy_source(
        &package.join("cursor-ide/workspace.json"),
        &ide.join("workspace.json"),
        project,
    );
    copy_source(
        &package.join("cursor-cli/synthetic-cli-session.jsonl"),
        &cli.join(session).join(format!("{session}.jsonl")),
        project,
    );
    let hash = Md5::digest(project)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    copy_source(
        &package.join("cursor-cli/meta.json"),
        &cursor.join(format!("chats/{hash}/{session}/meta.json")),
        project,
    );
    [
        (SourceKind::ClaudeJsonl, claude),
        (SourceKind::CodexJsonl, codex),
        (SourceKind::PiJsonl, pi),
        (SourceKind::OpenCodeSqliteV2, opencode),
        (SourceKind::CursorIdeComposer, ide),
        (SourceKind::CursorCliAgentJsonl, cli),
    ]
}

#[test]
fn six_route_fixtures_reach_accepted_receipts_through_desktop() {
    let mut fixture = Fixture::new(ALL_FORMATS, 0);
    let project = fixture.project.to_str().unwrap();
    let mut roots: Vec<_> = sources(&fixture.root, project)
        .into_iter()
        .map(|(source_kind, path)| SourceSelection {
            source_kind,
            path: path.to_str().unwrap().into(),
        })
        .collect();
    roots.sort();
    let projects: Vec<_> = roots
        .iter()
        .map(|root| ProjectSelection {
            source_kind: root.source_kind,
            source_path: root.path.clone(),
            project_path: project.into(),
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
