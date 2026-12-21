use super::*;

#[test]
fn pending_fingerprint_withholds_opencode_reports_and_hygiene_until_rechecked() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    publish_evidence_for_agent(
        &store,
        EvidenceFixture {
            agent: AgentKind::OpenCode.slug(),
            capabilities: SourceCapabilities::opencode(),
            session_id: "rehash",
            started_at_epoch: 150,
            status: PublishedEvidence::Ready,
            turn_count: 0,
        },
        |_| {},
        |_| {},
    );

    // The upgrade preserves the publication and generation until the worker checks the hash.
    for pending in [true, false] {
        store
            .lock()
            .execute(
                "UPDATE session SET strict_fingerprint_pending = ?1",
                [pending],
            )
            .unwrap();
        let report =
            reduce_on_snapshot(dir.path(), request(), &mut || {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(report.context.coverage.stale, u64::from(pending));
        assert_eq!(report.context.coverage.ready, u64::from(!pending));
        assert_eq!(report.assessed_sessions, u64::from(!pending));
        let rows = store
            .hygiene_summary_rows("native", 0, &Default::default())
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].settled, !pending);
        assert_eq!(rows[0].evidence_json.is_some(), !pending);
        assert_eq!(
            has_current_evidence_after(dir.path(), "native", "opencode", 100_000).unwrap(),
            !pending
        );
    }
}

#[test]
fn pending_fingerprint_blocks_findings_and_remediation_assessments() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    publish_mcp_findings(&store, "rehash", 120, &["server"]);
    let findings = || {
        list_current_findings(dir.path(), finding_request())
            .unwrap()
            .findings
    };
    let assessments = || {
        remediation_assessments(
            dir.path(),
            "native",
            "claude-code",
            DetectorId::UnusedMcpServers,
            100_000,
        )
        .unwrap()
        .assessments
    };
    let original = findings();
    assert_eq!(original.len(), 1);
    assert_eq!(assessments().len(), 1);
    store
        .lock()
        .execute("UPDATE session SET strict_fingerprint_pending = 1", [])
        .unwrap();
    assert!(findings().is_empty());
    assert!(assessments().is_empty());
    assert!(!revalidate_current_finding(dir.path(), &original[0]).unwrap());
}
