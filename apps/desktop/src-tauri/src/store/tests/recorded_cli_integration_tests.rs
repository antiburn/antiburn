//! Check delivery from recorded sessions without starting Desktop or an agent.

use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use antiburn_local::{
    analysis::{MemoryTurnRowStore, RawSource, SessionInput, SourceFormat},
    discovery::SourceStat,
    insights::{BadgeStatus, DetectorSelection, ReportCatalogs, session_badges_with_selection},
    model::AgentKind,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};

use super::{SessionKey, Store, database_file, selected_source::OpenCodeDatabaseBinding};

struct Case {
    key: SessionKey,
    findings: Vec<String>,
    not_assessed: Vec<String>,
}

/// Seed only the two tables that supply evidence badges. Never synthesize a finding.
fn seed(store: &Store, key: SessionKey, input: SessionInput) -> Result<Case> {
    let rows = MemoryTurnRowStore::new(&key.agent, &key.session_id);
    let pass = crate::analysis::evidence_pass_with_turn_rows(&[input], &|| false, Some(rows));
    if pass.evidence.is_none() {
        println!("aggregate blocked {} {:?}", key.agent, pass.outcome);
    }
    let evidence = pass
        .evidence
        .ok_or_else(|| anyhow::anyhow!("no evidence"))?;
    let mut findings = vec![];
    let mut not_assessed = vec![];
    for badge in session_badges_with_selection(
        &evidence,
        &ReportCatalogs::default(),
        &DetectorSelection::all(),
    ) {
        match badge.status {
            BadgeStatus::Finding => findings.push(badge.id.detector().key().to_owned()),
            BadgeStatus::NotAssessed(reason) => not_assessed.push(format!("{reason:?}")),
            BadgeStatus::Clean => {}
        }
    }
    findings.sort();
    let mut connection = store.lock();
    let tx = connection.transaction()?;
    let kind = if key.agent == "opencode" {
        "providerDb"
    } else {
        "file"
    };
    tx.execute(
        "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,first_seen_at,last_seen_at)
         VALUES('native',?1,?2,?3,?2,'now','now')",
        params![key.agent, key.session_id, kind],
    )?;
    tx.execute(
        "INSERT INTO session_evidence(environment_key,agent,session_id,status,evidence_json)
         VALUES('native',?1,?2,'ready',?3)",
        params![key.agent, key.session_id, serde_json::to_string(&evidence)?],
    )?;
    tx.commit()?;
    Ok(Case {
        key,
        findings,
        not_assessed,
    })
}

fn copy_file(source: &Path, target: &Path) -> Result<()> {
    ensure!(source.canonicalize()? == source && source.is_file());
    fs::create_dir_all(target.parent().unwrap())?;
    fs::copy(source, target)?;
    Ok(())
}

/// Only read JSONL transcripts at known depths. Skip artifact logs and symlinks.
fn transcripts(dir: &Path, depth: usize) -> Result<Vec<std::path::PathBuf>> {
    ensure!(dir.canonicalize()? == dir);
    let mut paths = vec![];
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if depth > 0 && kind.is_dir() {
            paths.extend(transcripts(&entry.path(), depth - 1)?);
        } else if depth == 0
            && kind.is_file()
            && entry.path().extension().is_some_and(|s| s == "jsonl")
        {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

fn files(
    root: &Path,
    home: &Path,
    store: &Store,
    agent: AgentKind,
    depth: usize,
) -> Result<Vec<Case>> {
    let (provider, dir, format) = match agent {
        AgentKind::Claude => ("claude", ".claude/projects", SourceFormat::ClaudeJsonl),
        AgentKind::Codex => ("codex", ".codex/sessions", SourceFormat::CodexRolloutJsonl),
        AgentKind::Pi => ("pi", ".pi/agent/sessions", SourceFormat::PiV3Jsonl),
        AgentKind::Cursor => (
            "cursor",
            ".cursor/projects",
            SourceFormat::CursorCliAgentJsonl,
        ),
        _ => unreachable!(),
    };
    let mut cases = vec![];
    let root = root.join(provider);
    for path in transcripts(&root.join(dir), depth)? {
        let copy = home.join(path.strip_prefix(&root)?);
        copy_file(&path, &copy)?;
        let id = match agent {
            AgentKind::Pi => {
                let text = fs::read_to_string(&copy)?;
                let header: Value = serde_json::from_str(text.lines().next().unwrap_or_default())?;
                ensure!(header["type"] == "session");
                header["id"].as_str().unwrap_or_default().to_owned()
            }
            AgentKind::Codex => {
                let text = fs::read_to_string(&copy)?;
                text.lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .find(|row| row["type"] == "session_meta")
                    .and_then(|row| row["payload"]["id"].as_str().map(str::to_owned))
                    .ok_or_else(|| anyhow::anyhow!("missing session metadata"))?
            }
            _ => copy.file_stem().unwrap().to_string_lossy().into_owned(),
        };
        ensure!(!id.is_empty());
        let key = SessionKey::new("native", agent.slug(), &id);
        cases.push(seed(
            store,
            key,
            SessionInput {
                agent: crate::agents::vendor_label(agent).into(),
                session_id: id,
                source: RawSource::File(copy),
                source_format: format,
                fork_parent_session_id: None,
            },
        )?);
    }
    Ok(cases)
}

fn opencode(root: &Path, home: &Path, store: &Store) -> Result<Vec<Case>> {
    let relative = ".local/share/opencode/opencode.db";
    let path = home.join(relative);
    copy_file(&root.join("oc").join(relative), &path)?;
    let wal = root.join("oc").join(relative).with_extension("db-wal");
    if wal.exists() {
        copy_file(&wal, &path.with_extension("db-wal"))?;
    }
    let binding = OpenCodeDatabaseBinding {
        database_path: path.clone(),
        file_identity: SourceStat::opencode_database_identity(&fs::File::open(&path)?)
            .ok_or_else(|| anyhow::anyhow!("missing database identity"))?,
    };
    let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut query = db.prepare("SELECT id FROM session_v2")?;
    let mut cases = vec![];
    for row in query.query_map([], |r| r.get::<_, String>(0))? {
        let id = row?;
        cases.push(seed(
            store,
            binding.session_key(&id),
            SessionInput {
                agent: "opencode".into(),
                session_id: id,
                source: RawSource::Sqlite(path.clone()),
                source_format: SourceFormat::OpenCodeSqliteV2,
                fork_parent_session_id: None,
            },
        )?);
    }
    Ok(cases)
}

/// Prevent access to user profiles and services. Discard the CLI's per-ID trace.
async fn checks(home: &Path, id: &str) -> Result<Option<Vec<String>>> {
    let profile = r#"(version 1)(allow default)(deny network*)
        (deny mach-lookup (global-name "com.apple.securityd"))
        (deny file-read* (subpath "/Users") (subpath "/private/tmp"))
        (allow file-read-metadata (literal "/private/tmp") (literal (param "ROOT")))
        (allow file-read* (subpath (param "HOME")))
        (deny file-write*)(allow file-write* (subpath (param "HOME")))"#;
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("/usr/bin/sandbox-exec")
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .current_dir(home)
            .arg("-D")
            .arg(format!("HOME={}", home.display()))
            .arg("-D")
            .arg(format!("ROOT={}", home.parent().unwrap().display()))
            .args(["-p", profile])
            .arg(home.join("candidate"))
            .args(["--config", "config.json", "checks", id])
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    if !output.status.success() {
        ensure!(
            output.status.code() == Some(1)
                && output.stdout.is_empty()
                && String::from_utf8_lossy(&output.stderr)
                    .contains("was not found in the Antiburn database")
        );
        return Ok(None);
    }
    let response: Value = serde_json::from_slice(&output.stdout)?;
    ensure!(response["session_id"] == id && response["freshness_evaluated"] == false);
    let mut ids = vec![];
    for check in response["checks"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing checks"))?
    {
        ensure!(check["source"] == "session_evidence_badge" && check["status"] == "finding");
        ids.push(check["check_id"].as_str().unwrap_or_default().to_owned());
    }
    ids.sort();
    Ok(Some(ids))
}

async fn measure(home: &Path, label: &str, cases: &[Case], raw: bool) -> Result<()> {
    ensure!(!cases.is_empty());
    let mut counts = BTreeMap::new();
    let (mut delivered, mut sessions, mut blocked) = (0, 0, 0);
    for case in cases {
        let id = if raw {
            case.key.provider_session_id()
        } else {
            &case.key.session_id
        };
        let first = checks(home, id).await.context("first lookup")?;
        let repeat = checks(home, id).await.context("repeat lookup")?;
        if raw {
            ensure!(first.is_none() && repeat.is_none());
            blocked += 1;
        } else {
            ensure!(
                first.as_ref() == Some(&case.findings),
                "unexpected findings"
            );
            ensure!(
                repeat.is_some_and(|items| items.is_empty()),
                "unexpected repeat"
            );
            delivered += case.findings.len();
            sessions += usize::from(!case.findings.is_empty());
            for key in case.findings.iter().chain(&case.not_assessed) {
                *counts.entry(key).or_insert(0usize) += 1;
            }
        }
    }
    println!(
        "aggregate {label} ids={} with_findings={sessions} delivered={delivered} suppressed={delivered} blocked_pairs={blocked}",
        cases.len()
    );
    for (key, count) in counts {
        println!("aggregate {label} {key}={count}");
    }
    Ok(())
}

async fn replay() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var("ANTIBURN_RECORDED_ROOT")?);
    ensure!(root.starts_with("/private/tmp") && root.canonicalize()? == root);
    let temp = tempfile::tempdir_in(&root)?;
    let home = temp.path();
    let candidate = std::path::PathBuf::from(std::env::var("ANTIBURN_RECORDED_CLI")?);
    copy_file(&candidate, &home.join("candidate"))?;
    let store = Store::open(&home.join("profile"))?;
    let configure = |state: &str| {
        let config = json!({
            "data_root": home, "app_identifier":"profile", "database_filename":database_file(),
            "state_file":home.join(state), "log_file":"/dev/null"
        });
        fs::write(home.join("config.json"), config.to_string())
    };
    configure("first.json")?;
    for (agent, depth) in [
        (AgentKind::Claude, 1),
        (AgentKind::Codex, 3),
        (AgentKind::Cursor, 3),
    ] {
        let cases = files(&root, home, &store, agent, depth)?;
        measure(home, agent.slug(), &cases, false).await?;
    }
    let cases = opencode(&root, home, &store)?;
    measure(home, "opencode-raw", &cases, true).await?;
    measure(home, "opencode-scoped", &cases, false).await?;
    let pi = files(&root, home, &store, AgentKind::Pi, 1)?;
    let nested = files(&root, home, &store, AgentKind::Pi, 4)?;
    ensure!(
        pi.iter().any(|case| !case.findings.is_empty()),
        "no positive delivery case"
    );
    measure(home, "pi", &pi, false).await?;
    measure(home, "pi-nested", &nested, false).await?;
    drop(store);
    fs::remove_dir_all(home.join(".pi"))?;
    configure("saved.json")?;
    measure(home, "pi-saved", &pi, false).await?;
    measure(home, "pi-nested-saved", &nested, false).await
}

#[tokio::test]
#[ignore = "requires isolated recordings and a local CLI candidate"]
async fn recorded_cli_delivery() {
    // Errors can include source paths or session IDs.
    assert!(replay().await.is_ok(), "recorded CLI replay failed");
}
