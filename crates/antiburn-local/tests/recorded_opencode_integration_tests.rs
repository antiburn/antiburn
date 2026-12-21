//! Set ANTIBURN_RECORDED_OPENCODE_DB to an isolated, idle OpenCode V2 database.
//! Replay all roots in place. Print only counts and badge states.

use std::{collections::BTreeMap, path::PathBuf};

use antiburn_local::analysis::*;
use antiburn_local::insights::{BadgeId, BadgeStatus, ReportCatalogs, session_badges};
use antiburn_local::remediation::{FindingAssessment, assess_detector};
use rusqlite::{Connection, OpenFlags, Row};

struct Saved {
    sources: usize,
    assistants: usize,
    usage_rows: usize,
    tools: u64,
    aggregate: TokenClasses,
    retained: TokenClasses,
}

fn tokens(row: &Row<'_>, start: usize) -> rusqlite::Result<TokenClasses> {
    Ok(TokenClasses {
        input_tokens: row.get(start)?,
        visible_output_tokens: row.get(start + 1)?,
        reasoning_tokens: row.get(start + 2)?,
        cache_read_tokens: row.get(start + 3)?,
        cache_write_tokens: row.get(start + 4)?,
    })
}

/// Count a fork's copied prefix only in the original session.
fn saved(db: &Connection, id: &str) -> rusqlite::Result<Saved> {
    db.query_row(
        "WITH RECURSIVE members(id) AS (
             SELECT ?1 UNION SELECT s.id FROM session_v2 s JOIN members m ON s.parent_id=m.id
         ), totals AS (
             SELECT count(*) AS sources, sum(tokens_input), sum(tokens_output),
                    sum(tokens_reasoning), sum(tokens_cache_read), sum(tokens_cache_write)
             FROM session_v2 JOIN members USING(id)
         ), requests AS (
             SELECT m.id, m.session_id, m.data FROM members
             JOIN session_v2 s USING(id) JOIN session_message m ON m.session_id=s.id
             LEFT JOIN session_message b ON b.session_id=s.fork_session_id
                 AND b.id=json_extract(s.fork_boundary,'$.messageID')
             WHERE m.type='assistant' AND (s.fork_session_id IS NULL OR
                 m.seq>b.seq OR (m.seq=b.seq AND json_extract(s.fork_boundary,'$.type')='before'))
         )
         SELECT totals.*, count(r.id), count(json_extract(r.data,'$.tokens')),
                (SELECT count(*) FROM requests q JOIN session_part p
                 ON p.message_id=q.id AND p.session_id=q.session_id WHERE p.type='tool'),
                coalesce(sum(json_extract(r.data,'$.tokens.input')),0),
                coalesce(sum(json_extract(r.data,'$.tokens.output')),0),
                coalesce(sum(json_extract(r.data,'$.tokens.reasoning')),0),
                coalesce(sum(json_extract(r.data,'$.tokens.cache.read')),0),
                coalesce(sum(json_extract(r.data,'$.tokens.cache.write')),0)
         FROM totals LEFT JOIN requests r ON true",
        [id],
        |row| {
            Ok(Saved {
                sources: row.get(0)?,
                aggregate: tokens(row, 1)?,
                assistants: row.get(6)?,
                usage_rows: row.get(7)?,
                tools: row.get(8)?,
                retained: tokens(row, 9)?,
            })
        },
    )
}

fn replay(input: &SessionInput) -> (SessionMetrics, SessionEvidence) {
    let reader = reader_for_input(input);
    let metrics = SessionMetricsAccumulator::new("opencode", &input.session_id);
    let evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: input.agent.clone(),
        session_id: input.session_id.clone(),
        kind: SourceKind::Sqlite,
        capabilities: reader.capabilities(input),
    });
    let store = MemoryTurnRowStore::new("opencode", &input.session_id);
    let rows = TurnRowSink::new(store, &input.session_id, None);
    let mut sink = CompositeSink::with_turn_rows(metrics, evidence, rows);
    let Ok(outcome) = reader.visit(input, &mut sink) else {
        panic!("OpenCode replay failed");
    };
    sink.observe_source_outcome(outcome);
    assert!(!sink.turn_row_write_failed());
    (sink.metrics().unwrap(), sink.evidence().unwrap())
}

#[test]
#[ignore = "requires ANTIBURN_RECORDED_OPENCODE_DB with isolated session data"]
fn replay_recorded_opencode() -> rusqlite::Result<()> {
    let path = PathBuf::from(std::env::var_os("ANTIBURN_RECORDED_OPENCODE_DB").unwrap());
    assert!(path.is_absolute() && path.is_file());
    let Ok(db) = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        panic!("Cannot open recorded database");
    };
    let mut roots =
        db.prepare("SELECT id, fork_session_id FROM session_v2 WHERE parent_id IS NULL")?;
    let catalogs = ReportCatalogs::default();
    let mut statuses = BTreeMap::<String, usize>::new();
    let (mut sources, mut sessions, mut empty, mut differences) = (0, 0, 0, 0);
    let (mut assistants, mut usage_rows, mut tools) = (0, 0, 0);
    for root in roots.query_map([], |row| {
        Ok(SessionInput {
            agent: "opencode".into(),
            session_id: row.get(0)?,
            source: RawSource::Sqlite(path.clone()),
            source_format: SourceFormat::OpenCodeSqliteV2,
            fork_parent_session_id: row.get(1)?,
        })
    })? {
        let input = root?;
        let expected = saved(&db, &input.session_id)?;
        sources += expected.sources;
        if expected.assistants == 0 {
            empty += 1;
            continue;
        }
        sessions += 1;
        assistants += expected.assistants;
        usage_rows += expected.usage_rows;
        tools += expected.tools;
        differences += usize::from(expected.aggregate != expected.retained);
        let (metrics, evidence) = replay(&input);
        let accounting = metrics.accounting.unwrap();
        assert_eq!(accounting.aggregate_tokens, Some(expected.aggregate));
        assert_eq!(accounting.retained_tokens, Some(expected.retained));
        let calls = match &evidence.tools {
            EvidenceValue::Complete(t) | EvidenceValue::Partial { observed: t, .. } => {
                t.by_name.values().map(|tool| tool.calls).sum::<u64>()
            }
            _ => 0,
        };
        assert_eq!(calls, expected.tools);
        for badge in session_badges(&evidence, &catalogs) {
            *statuses
                .entry(format!("{:?} {:?}", badge.id, badge.status))
                .or_default() += 1;
            let assessment = assess_detector(badge.id.detector(), &evidence, &catalogs);
            assert_eq!(
                badge.status == BadgeStatus::Clean,
                matches!(assessment, FindingAssessment::Clean)
            );
            assert_eq!(
                badge.status == BadgeStatus::Finding,
                matches!(assessment, FindingAssessment::Findings(_))
            );
            if badge.id == BadgeId::ModelOverthinking {
                assert!(matches!(badge.status, BadgeStatus::NotAssessed(_)));
            }
        }
    }
    assert!(sessions > 0);
    println!(
        "sources={sources} analyzed={sessions} without_assistants={empty} assistants={assistants} usage_rows={usage_rows} tools={tools} differing_totals={differences}"
    );
    for (status, count) in statuses {
        println!("{status}: {count}");
    }
    Ok(())
}
