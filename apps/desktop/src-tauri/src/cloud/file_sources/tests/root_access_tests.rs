use super::{CursorRoots, SourceKind, standard_roots};
use std::{fs, os::unix::fs::symlink};

#[test]
fn standard_roots_reports_a_rejected_alias_as_incomplete() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().canonicalize().unwrap();
    fs::create_dir(home.join(".codex")).unwrap();
    let alias = home.join(".codex/sessions");
    symlink(home.join("missing"), &alias).unwrap();
    let (roots, partial) = standard_roots(&home);
    assert!(partial);
    assert!(
        roots
            .iter()
            .all(|root| root.path != alias.to_str().unwrap())
    );
}

#[test]
fn cursor_root_listing_marks_rejected_aliases_as_partial_and_keeps_healthy_roots() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let missing = root.join("missing");
    let alias = root.join("alias");
    symlink(&missing, &alias).unwrap();
    let projects = root.join("projects");
    let healthy = projects.join("healthy/agent-transcripts");
    fs::create_dir_all(&healthy).unwrap();
    let kind = SourceKind::CursorCliAgentJsonl;
    let mut listing = CursorRoots {
        parents: [(kind, missing), (kind, projects)].into(),
        ..Default::default()
    };
    while !listing.complete() {
        listing.advance(&|| true);
    }
    assert!(!listing.partial);

    listing.parents.push_back((kind, alias));
    listing.advance(&|| true);
    assert!(listing.complete());
    assert!(listing.partial);
    assert_eq!(listing.roots.len(), 1);
    assert_eq!(listing.roots[0].path, healthy.to_str().unwrap());
}

#[cfg(target_os = "macos")]
#[test]
fn cursor_root_listing_reports_protected_parents_as_partial() {
    let mut listing = CursorRoots {
        parents: [(
            SourceKind::CursorCliAgentJsonl,
            antiburn_local::paths::home_dir()
                .unwrap()
                .join("Documents/antiburn-source-inventory-test"),
        )]
        .into(),
        ..Default::default()
    };
    listing.advance(&|| true);
    assert!(listing.complete());
    assert!(listing.partial);
    assert!(listing.roots.is_empty());
}
