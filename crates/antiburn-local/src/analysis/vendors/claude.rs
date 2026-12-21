//! Claude Code adapter — the richest source of token + tool data.
//!
//! Claude stores one JSONL transcript per session at
//! `~/.claude/projects/<encoded>/<session_id>.jsonl`. Each line is a JSON
//! record; assistant lines carry `message.usage` (input/output/cache tokens)
//! and `message.content[]` with `text` / `thinking` / `tool_use` parts, while
//! user lines carry `tool_result` blocks that flag errors.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read};
use std::path::Path;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::analysis::evidence::{
    ProviderIncident, ProviderIncidentKind, QuotaConfidence, QuotaHitSeverity, QuotaIncident,
    QuotaLimitKind, QuotaResetClock,
};
use crate::analysis::framing::{BoundedJsonlReader, FramedRecord, PartialReason, RecordSkip};
use crate::analysis::initial_context::{ClaudeContextAccumulator, parse_markdown_bullet};
use crate::analysis::interface::{
    ContextSourceKind, ContextWindowSource, EvidenceObservation, NormalizedRecord, RawSource,
    RecordSink, ResumedVisit, SessionCollector, SessionInput, SessionReader, SessionSummary,
    ToolResultChange, ToolResultCompleteness, ToolResultObservation, ToolResultPosition,
    ToolResultStatus, TurnContent, UserMessage, UserMessageChange, UserMessageCompleteness,
    UserMessageOrigin, UserMessagePart, UserMessagePosition, UserMessageScope, VisitOutcome,
};
use crate::analysis::model::{NormalizedEvent, NormalizedSession, ToolCall, Usage};
use crate::analysis::records::{
    RecordShape, context_observations, evidence_observations, extract_content_parts,
    is_inert_recognized_eventless, is_inert_unrecognized, is_recognized_eventless, parse_record,
    parse_ts, record_discriminator, thread_identity_field, thread_link_observation,
};
use crate::analysis::resume::{AdapterResume, StreamSnapshot};
use crate::analysis::source_validity::{AppendOnlyGuarantee, PinnedSource, SourceClaim};
use crate::analysis::threads::ThreadResolver;
use crate::discovery::SubagentMeta;

mod ancestry;
mod native;
mod retained_root;
mod scope;

/// The marker Claude Code writes into a `Skill` tool's transcript output,
/// naming the skill's base directory. Its presence records the skill as one
/// that actually ran, distinct from a `<command-name>` that merely typed the
/// skill's slash command.
const SKILL_BASE_MARKER: &str = "Base directory for this skill:";

/// The longest IANA zone name the reset parser accepts. Real names are far
/// shorter. The bound stops a malformed text from holding a large string.
const MAX_RESET_ZONE_LEN: usize = 64;

/// Flatten a record's message text — string content, or the `text` of its content
/// blocks — for scanning `<command-name>` tags and skill base-directory markers.
fn record_text(value: &Value) -> String {
    let Some(obj) = value.as_object() else {
        return String::new();
    };
    let content = obj
        .get("message")
        .and_then(|m| m.as_object())
        .and_then(|m| m.get("content"))
        .or_else(|| obj.get("content"));
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => {
            let mut out = String::new();
            for item in items {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    out.push_str(text);
                    out.push('\n');
                }
            }
            out
        }
        _ => String::new(),
    }
}

/// Keep a mixed user record's text under user authority while its result
/// blocks remain tool results. The shared parser treats result-only records
/// as tool turns, so restore user authority only when native user text exists.
fn has_claude_user_text(value: &Value) -> bool {
    let Some(content) = value
        .get("message")
        .and_then(|message| message.get("content"))
    else {
        return false;
    };
    match content {
        Value::String(text) => !text.is_empty(),
        Value::Array(blocks) => blocks.iter().any(|block| {
            block.get("type").and_then(Value::as_str) == Some("text")
                && block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty())
        }),
        _ => false,
    }
}

/// Returns true for Claude lifecycle records that carry no normalized event.
/// Keep this allowlist local because these records are Claude-specific and
/// some other JSONL vendors use the same top-level `system` discriminator.
fn is_claude_eventless(value: &Value) -> bool {
    match value.get("type").and_then(Value::as_str) {
        Some("fork-context-ref") => true,
        Some("system") => matches!(
            value.get("subtype").and_then(Value::as_str),
            Some("away_summary" | "stop_hook_summary" | "turn_duration")
        ),
        _ => false,
    }
}

/// Parses a Claude `uuid` string into a compact `u128`. Reads the hex
/// digits only and ignores dashes, case-insensitive. Returns `None` when
/// `uuid` holds anything but exactly 32 hex digits, so a non-standard
/// identity never collides with a real one.
fn parse_uuid_u128(uuid: &str) -> Option<u128> {
    let mut value: u128 = 0;
    let mut digits = 0u32;
    for ch in uuid.chars() {
        if ch == '-' {
            continue;
        }
        let digit = ch.to_digit(16)?;
        if digits == 32 {
            return None;
        }
        value = (value << 4) | u128::from(digit);
        digits += 1;
    }
    (digits == 32).then_some(value)
}

/// Record the skill name from every "Base directory for this skill: <path>" marker
/// in `text` — the set of skills that actually loaded this session.
fn collect_skill_base_names_from_text(text: &str, out: &mut HashSet<String>) {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(SKILL_BASE_MARKER)
            && let Some(name) = skill_base_name_from_path(rest)
        {
            out.insert(name);
        }
    }
}

/// Skill name from a base-directory marker path: the final path segment, or its
/// parent when the path points straight at the `SKILL.md` file. Cross-platform
/// (splits on `/` and `\`).
pub(crate) fn skill_base_name_from_path(path: &str) -> Option<String> {
    let mut segments: Vec<&str> = path
        .trim()
        .trim_matches(['`', '"', '\''])
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    let last = segments.pop()?;
    if last.eq_ignore_ascii_case("SKILL.md") {
        return segments.pop().map(str::to_string);
    }
    Some(last.to_string())
}

/// The `<command-name>` values in `text`, leading `/` stripped:
/// `<command-name>/code-review</command-name>` → `"code-review"`.
fn command_names_in_text(text: &str) -> Vec<String> {
    const OPEN: &str = "<command-name>";
    const CLOSE: &str = "</command-name>";
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find(CLOSE) else {
            break;
        };
        let name = after[..end].trim().trim_start_matches('/').trim();
        if !name.is_empty() {
            out.push(name.to_string());
        }
        rest = &after[end + CLOSE.len()..];
    }
    out
}

/// Preserve the command's full identity when its skill directory appears in the transcript.
fn command_skill_name(command: &str, skill_base_names: &HashSet<String>) -> Option<String> {
    if skill_base_names.contains(command) {
        return Some(command.to_string());
    }
    let bare = command.rsplit(':').next().unwrap_or(command);
    skill_base_names.contains(bare).then(|| command.to_string())
}

/// The skill descriptions from a `skill_listing` attachment: each `- name:
/// description` line becomes a `ContextSource` observation for the named
/// skill. Only Claude's transcript writes this attachment type.
fn skill_listing_observations(value: &Value) -> Vec<EvidenceObservation> {
    let Some(attachment) = value.get("attachment") else {
        return Vec::new();
    };
    if attachment.get("type").and_then(Value::as_str) != Some("skill_listing") {
        return Vec::new();
    }
    attachment
        .get("content")
        .and_then(Value::as_str)
        .into_iter()
        .flat_map(|content| content.lines())
        .filter_map(|line| {
            let (name, description, _) = parse_markdown_bullet(line)?;
            Some(EvidenceObservation::ContextSource {
                kind: ContextSourceKind::Skill,
                name,
                description: (!description.is_empty()).then_some(description),
            })
        })
        .collect()
}

fn skill_resource_observations(value: &Value) -> Vec<EvidenceObservation> {
    match value.get("type").and_then(Value::as_str) {
        Some("user" | "human") if value.get("isMeta").and_then(Value::as_bool) == Some(true) => {
            let text = record_text(value);
            let Some(path) = text.strip_prefix("Base directory for this skill: ") else {
                return Vec::new();
            };
            let Some((path, document)) = path.split_once('\n') else {
                return Vec::new();
            };
            if document.trim().is_empty() {
                return Vec::new();
            }
            skill_base_name_from_path(path)
                .map(|name| EvidenceObservation::SkillInjection {
                    name,
                    invoked: false,
                })
                .into_iter()
                .collect()
        }
        Some("attachment") => {
            let Some(attachment) = value.get("attachment") else {
                return Vec::new();
            };
            match attachment.get("type").and_then(Value::as_str) {
                Some("invoked_skills") => attachment
                    .get("skills")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|skill| {
                        let name = skill.get("name")?.as_str()?.trim();
                        let path = skill.get("path")?.as_str()?.trim();
                        let content = skill.get("content")?.as_str()?.trim();
                        if name.is_empty() || path.is_empty() || content.is_empty() {
                            return None;
                        }
                        Some(EvidenceObservation::SkillInjection {
                            name: name.to_owned(),
                            invoked: true,
                        })
                    })
                    .collect(),
                Some("dynamic_skill") => {
                    if attachment
                        .get("skillDir")
                        .and_then(Value::as_str)
                        .is_none_or(str::is_empty)
                        || attachment
                            .get("displayPath")
                            .and_then(Value::as_str)
                            .is_none_or(str::is_empty)
                    {
                        return Vec::new();
                    }
                    attachment
                        .get("skillNames")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .filter(|name| !name.trim().is_empty())
                        .map(|name| EvidenceObservation::ContextSource {
                            kind: ContextSourceKind::Skill,
                            name: name.trim().to_owned(),
                            description: None,
                        })
                        .collect()
                }
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// Maps one failed-API-request `assistant` record to a quota incident or a
/// provider incident. Reviewed against the harness version `2.1.270`
/// bundle; the same top-level shape was seen back to at least `2.1.185`.
/// Reads `type`, `isApiErrorMessage`, `timestamp`, `apiErrorStatus`, and
/// `error`. A quota incident also reads `message.content[].text` through
/// [`quota_text_detail`], which is the only place the limit family and the
/// stated reset time appear. That text is free and unpinned, so the parser
/// keeps none of it: it stores the two parsed values and drops the string.
/// A failed match costs only those two values; `apiErrorStatus` still
/// proves the refusal.
///
/// `apiErrorStatus` (an HTTP status) wins over `error` (Claude Code's own
/// coarser classification) when both are present. `error: "unknown"` with
/// no status is the connection-refused case, but the label is too broad to
/// claim a connection failure without reading the message text, so it maps
/// to `None`; [`ProviderIncidentKind::Connection`] stays Codex-only for now.
///
/// `last_model` is the caller's `state.last_seen_model`, read before this
/// record's own `message.model` (always the literal `"<synthetic>"` on an
/// API error record) can overwrite it. A last-seen model of `"<synthetic>"`
/// itself (no real request observed yet) becomes `None`.
fn api_error_observation(value: &Value, last_model: Option<&str>) -> Option<EvidenceObservation> {
    if value.get("type").and_then(Value::as_str) != Some("assistant")
        || value.get("isApiErrorMessage").and_then(Value::as_bool) != Some(true)
    {
        return None;
    }
    let ts_ms = parse_ts(value.get("timestamp")?)?;
    let status = value
        .get("apiErrorStatus")
        .and_then(Value::as_u64)
        .and_then(|status| u16::try_from(status).ok());
    let error = value.get("error").and_then(Value::as_str);
    let model = last_model
        .filter(|model| *model != "<synthetic>")
        .map(ToOwned::to_owned);

    let kind = match (status, error) {
        (Some(529), _) => ProviderIncidentKind::Capacity,
        (Some(500..=599), _) => ProviderIncidentKind::ServerError,
        (Some(429), _) => return Some(quota_observation(value, ts_ms, model)),
        (None, Some("server_error")) => ProviderIncidentKind::ServerError,
        (None, Some("rate_limit")) => return Some(quota_observation(value, ts_ms, model)),
        _ => return None,
    };
    Some(EvidenceObservation::ProviderIncident(ProviderIncident {
        ts_ms,
        kind,
        model,
    }))
}

/// Builds the quota incident for one Claude limit error. The message text
/// carries the limit family and the stated reset time. The record's own
/// fields carry everything else.
fn quota_observation(value: &Value, ts_ms: i64, model: Option<String>) -> EvidenceObservation {
    let (limit_kind, reset_clock) = quota_text_detail(&record_text(value));
    EvidenceObservation::QuotaIncident(QuotaIncident {
        ts_ms,
        limit_kind,
        severity: QuotaHitSeverity::HardHit,
        model,
        reset_ts_ms: None,
        reset_clock,
        utilization_pct: None,
        confidence: QuotaConfidence::Observed,
    })
}

/// Names the limit family and reads the stated reset time from one Claude
/// limit-error text. An example text is
/// `You've hit your session limit · resets 2:30pm (Australia/Sydney)`.
///
/// The harness writes this text for the user and can change it. An
/// unrecognized family becomes [`QuotaLimitKind::RateLimit`], which is what
/// the status code alone proves.
fn quota_text_detail(text: &str) -> (QuotaLimitKind, Option<QuotaResetClock>) {
    let limit_kind = if text.contains("weekly limit") {
        QuotaLimitKind::Weekly
    } else if text.contains("session limit") {
        QuotaLimitKind::RollingWindow
    } else {
        QuotaLimitKind::RateLimit
    };
    (limit_kind, parse_reset_clock(text))
}

/// Reads the `resets <time> (<zone>)` part of a Claude limit-error text.
///
/// The time is a local clock time with a named zone. The parser keeps both
/// and resolves neither. An instant needs a zone database, and this crate
/// holds none. Returns `None` for any text that does not match exactly.
fn parse_reset_clock(text: &str) -> Option<QuotaResetClock> {
    let (clock, rest) = text.split_once("resets ")?.1.split_once(" (")?;
    let (zone, after) = rest.split_once(')')?;
    // The doc above promises an exact match. Text after the zone means the
    // harness wrote a shape this parser does not know, so the clock it reads
    // is a guess. A guess here becomes a stated wait on the Overview.
    if !after.trim().is_empty() {
        return None;
    }
    let zone_is_name = !zone.is_empty()
        && zone.len() <= MAX_RESET_ZONE_LEN
        && zone
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/_+-".contains(&byte));
    if !zone_is_name {
        return None;
    }
    let clock = clock.trim().to_ascii_lowercase();
    let split = clock.len().checked_sub(2)?;
    // The suffix is ASCII, so `split` is always a character boundary.
    let past_noon = match &clock.as_bytes()[split..] {
        b"am" => 0u8,
        b"pm" => 12u8,
        _ => return None,
    };
    let (hour, minute) = match clock[..split].split_once(':') {
        Some((hour, minute)) => (hour.parse::<u8>().ok()?, minute.parse::<u8>().ok()?),
        None => (clock[..split].parse::<u8>().ok()?, 0),
    };
    if !(1..=12).contains(&hour) || minute > 59 {
        return None;
    }
    Some(QuotaResetClock {
        hour: (hour % 12) + past_noon,
        minute,
        zone: zone.to_owned(),
    })
}

/// The `uuid` set to skip when replaying `path`: everything
/// [`sidecar_fork_skip_uuids`] finds, unioned with everything
/// [`fork_parent_session_skip_uuids`] finds from `fork_parent_session_id`
/// (the shell's own resume-as-fork link, phase 2). Either source can be
/// empty; a session with neither kind of fork returns an empty set.
///
/// A parent can appear or change between passes. Read linked forks in
/// full so the same skip set applies to every record.
fn replay_skip_uuids(path: &Path, fork_parent_session_id: Option<&str>) -> HashSet<String> {
    let mut uuids = sidecar_fork_skip_uuids(path);
    uuids.extend(fork_parent_session_skip_uuids(path, fork_parent_session_id));
    uuids
}

/// The `uuid` set of `path`'s direct sidecar replay source, when `path` is a
/// fork sub-agent transcript (a `.meta.json` sidecar with `isFork: true`).
/// Empty when `path` is not a sidecar fork, or when its `.meta.json`
/// sidecar or its replay source cannot be read: this fails open, so a
/// session with an unreadable parent still shows its duplicate records
/// rather than silently dropping data.
///
/// A fork sub-agent transcript replays its parent agent's records (same
/// `uuid`) before it appends its own new records. The direct parent covers
/// a whole fork chain: the parent transcript already holds its own replayed
/// records, so the direct parent's `uuid` set covers the chain transitively.
fn sidecar_fork_skip_uuids(path: &Path) -> HashSet<String> {
    let Some(meta) = read_fork_meta(path) else {
        return HashSet::new();
    };
    if !meta.is_fork {
        return HashSet::new();
    }
    let Some(parent_path) = fork_parent_path(path, meta.parent_agent_id.as_deref()) else {
        return HashSet::new();
    };
    let Ok(file) = File::open(&parent_path) else {
        return HashSet::new();
    };
    collect_record_uuids(BufReader::new(file))
}

/// `fork_parent_session_id`'s `uuid` set for `path`, when the shell has
/// already linked this Claude session to a fork parent (phase 2's own
/// lineage, not the sidecar mechanism above). Empty when
/// `fork_parent_session_id` is `None`, when the parent file cannot be
/// read, or when `path` is a sub-agent transcript already claimed by the
/// sidecar mechanism — that mechanism names the exact parent agent id and
/// takes priority over guessing a same-named sibling under the parent
/// session.
///
/// Covers two shapes: `path` the top-level file `<dir>/<id>.jsonl` reads
/// `<dir>/<parent-id>.jsonl`; a sub-agent file
/// `<dir>/<id>/subagents/<name>` reads `<dir>/<parent-id>/subagents/<name>`.
/// A missing parent file yields no uuids either way — the parent may have
/// been deleted, and a later phase may fall back to the store.
fn fork_parent_session_skip_uuids(
    path: &Path,
    fork_parent_session_id: Option<&str>,
) -> HashSet<String> {
    let Some(parent_session_id) = fork_parent_session_id else {
        return HashSet::new();
    };
    if is_subagent_path(path) && read_fork_meta(path).is_some_and(|meta| meta.is_fork) {
        return HashSet::new();
    }
    let Some(parent_path) = fork_parent_session_path(path, parent_session_id) else {
        return HashSet::new();
    };
    let Ok(file) = File::open(&parent_path) else {
        return HashSet::new();
    };
    collect_record_uuids(BufReader::new(file))
}

/// True when `path` sits in a session's `subagents/` directory, i.e.
/// `<dir>/<session-id>/subagents/<name>` rather than `<dir>/<session-id>.jsonl`.
fn is_subagent_path(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "subagents")
}

/// Reads and parses `path`'s `.meta.json` sidecar. `None` when the sidecar
/// is missing or is not valid JSON in the expected shape — the caller treats
/// that the same as "not a fork".
fn read_fork_meta(path: &Path) -> Option<SubagentMeta> {
    let meta_path = path.with_extension("meta.json");
    let content = std::fs::read_to_string(meta_path).ok()?;
    serde_json::from_str(&content).ok()
}

/// The direct replay source for a fork sub-agent transcript at `path`.
///
/// `parent_agent_id`, when present, names a sibling sub-agent transcript in
/// the same `subagents/` directory. Its absence means the fork's parent is
/// the top-level session: `path` sits at `<dir>/<session-id>/subagents/agent-*.jsonl`,
/// so the session's own transcript is `<dir>/<session-id>.jsonl`.
fn fork_parent_path(path: &Path, parent_agent_id: Option<&str>) -> Option<std::path::PathBuf> {
    let subagents_dir = path.parent()?;
    if let Some(parent_agent_id) = parent_agent_id {
        return Some(subagents_dir.join(format!("agent-{parent_agent_id}.jsonl")));
    }
    let session_dir = subagents_dir.parent()?;
    let session_id = session_dir.file_name()?.to_str()?;
    Some(session_dir.parent()?.join(format!("{session_id}.jsonl")))
}

/// `path`'s own sibling under `parent_session_id`, same shape, used to find
/// `fork_parent_session_id`'s replay source. Handles the top-level
/// transcript (`<dir>/<id>.jsonl` → `<dir>/<parent-id>.jsonl`) and a
/// sub-agent transcript (`<dir>/<id>/subagents/<name>` →
/// `<dir>/<parent-id>/subagents/<name>`).
fn fork_parent_session_path(path: &Path, parent_session_id: &str) -> Option<std::path::PathBuf> {
    if is_subagent_path(path) {
        let subagents_dir = path.parent()?;
        let session_dir = subagents_dir.parent()?;
        let dir = session_dir.parent()?;
        let file_name = path.file_name()?;
        return Some(
            dir.join(parent_session_id)
                .join("subagents")
                .join(file_name),
        );
    }
    let dir = path.parent()?;
    Some(dir.join(format!("{parent_session_id}.jsonl")))
}

/// Every `uuid` a JSONL source declares at the top level of a record. A line
/// that fails to parse as JSON, or carries no `uuid`, contributes nothing —
/// the caller only needs the identities it can be sure of.
fn collect_record_uuids(reader: impl BufRead) -> HashSet<String> {
    let mut uuids = HashSet::new();
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(uuid) = thread_identity_field(&value, "uuid") {
            uuids.insert(uuid);
        }
    }
    uuids
}

pub struct ClaudeSessionReader;

pub(crate) mod live;

impl SessionReader for ClaudeSessionReader {
    fn agent(&self) -> &'static str {
        "claude"
    }

    fn capabilities(&self, _input: &SessionInput) -> crate::analysis::SourceCapabilities {
        crate::analysis::SourceCapabilities::claude()
    }

    fn normalize(&self, input: &SessionInput) -> anyhow::Result<NormalizedSession> {
        let mut collector = SessionCollector::new(input.agent.clone(), input.session_id.clone());
        self.visit(input, &mut collector)?;
        collector.into_session()
    }

    fn visit(
        &self,
        input: &SessionInput,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<VisitOutcome> {
        (|| -> anyhow::Result<VisitOutcome> {
            let state = match &input.source {
                RawSource::File(path) => {
                    let replayed_uuids =
                        replay_skip_uuids(path, input.fork_parent_session_id.as_deref());
                    let file = File::open(path)?;
                    self.visit_reader(
                        BufReader::new(file),
                        &|| false,
                        sink,
                        &replayed_uuids,
                        ClaudeStreamState::for_input(input),
                    )?
                }
                RawSource::Jsonl(content) => {
                    let suffix: &[u8] = if content.ends_with('\n') { b"" } else { b"\n" };
                    let source = Cursor::new(content.as_bytes()).chain(suffix);
                    self.visit_reader(
                        BufReader::new(source),
                        &|| false,
                        sink,
                        &HashSet::new(),
                        ClaudeStreamState::for_input(input),
                    )?
                }
                RawSource::Sqlite(path) => {
                    anyhow::bail!(
                        "sqlite source must be handled by the sqlite adapter: {}",
                        path.display()
                    )
                }
                RawSource::ClineBundle { .. } => {
                    anyhow::bail!("Cline bundle is not a Claude source")
                }
                RawSource::KiroCliV2Bundle { .. } => {
                    anyhow::bail!("Kiro bundle is not a Claude source")
                }
                RawSource::KiroCliV3Bundle { .. } => {
                    anyhow::bail!("Kiro bundle is not a Claude source")
                }
                RawSource::CopilotCliBundle { .. } => {
                    anyhow::bail!("Copilot bundle is not a Claude source")
                }
            };
            sink.finish(state.into_summary());
            Ok(VisitOutcome::Unvalidated)
        })()
        .with_context(|| format!("reading claude session {}", input.session_id))
    }

    fn visit_claimed(
        &self,
        input: &SessionInput,
        claim: &SourceClaim,
        guarantee: AppendOnlyGuarantee,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<VisitOutcome> {
        ClaudeSessionReader::visit_claimed(self, input, claim, guarantee, cancel, sink)
    }

    fn visit_claimed_resumed(
        &self,
        input: &SessionInput,
        claim: &SourceClaim,
        resume: &StreamSnapshot,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<ResumedVisit> {
        ClaudeSessionReader::visit_claimed_resumed(self, input, claim, resume, cancel, sink)
    }

    fn empty_resume_state(&self) -> Option<crate::analysis::resume::AdapterSnapshot> {
        Some(ClaudeSessionReader::empty_adapter_snapshot())
    }
}

impl ClaudeSessionReader {
    /// Identify a record independently of batch boundaries. A prefix scan can
    /// resume without its earlier parents, so check each non-UUID record as
    /// a retained start and require an exact match of the entire record.
    pub fn replay_key(record: &str) -> Option<[u8; 32]> {
        use sha2::{Digest, Sha256};

        let value = serde_json::from_str::<Value>(record).ok()?;
        if let Some(uuid) =
            thread_identity_field(&value, "uuid").and_then(|id| parse_uuid_u128(&id))
        {
            return Some(Sha256::digest(uuid.to_be_bytes()).into());
        }
        retained_root::ClaudeRetainedRoot::replay_fingerprint(&value)
    }

    /// A fresh [`ClaudeStreamState`], serialized. A caller starting the
    /// first resumable pass over a source (no snapshot from a prior pass
    /// exists yet) uses this to build a [`StreamSnapshot`] with
    /// [`ResumePoint::offset`] zero: see
    /// [`SessionReader::visit_claimed_resumed`]'s doc comment for why that
    /// one method covers both cases.
    pub fn empty_adapter_snapshot() -> crate::analysis::resume::AdapterSnapshot {
        crate::analysis::resume::AdapterSnapshot(
            postcard::to_allocvec(&ClaudeStreamState::default())
                .expect("a default ClaudeStreamState always encodes"),
        )
    }

    pub fn visit_claimed(
        &self,
        input: &SessionInput,
        claim: &SourceClaim,
        guarantee: AppendOnlyGuarantee,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<VisitOutcome> {
        (|| -> anyhow::Result<VisitOutcome> {
            let RawSource::File(path) = &input.source else {
                anyhow::bail!("a claimed Claude source must be a file");
            };
            let replayed_uuids = replay_skip_uuids(path, input.fork_parent_session_id.as_deref());
            let mut pinned = match PinnedSource::open(path, claim.clone())? {
                Ok(pinned) => pinned,
                Err(reason) => return Ok(VisitOutcome::SourceChanged(reason)),
            };
            let limit = match guarantee {
                AppendOnlyGuarantee::Evidenced => claim.boundary,
                AppendOnlyGuarantee::Absent => u64::MAX,
            };
            let state = self.visit_reader(
                BufReader::new(pinned.reader(limit)),
                cancel,
                sink,
                &replayed_uuids,
                ClaudeStreamState::for_input(input),
            )?;
            let outcome = match guarantee {
                AppendOnlyGuarantee::Evidenced => match pinned.recheck_prefix()? {
                    Some(reason) => VisitOutcome::SourceChanged(reason),
                    None => VisitOutcome::AcceptedPrefix {
                        boundary: claim.boundary,
                    },
                },
                AppendOnlyGuarantee::Absent => match pinned.recheck_full()? {
                    Some(reason) => VisitOutcome::SourceChanged(reason),
                    None => VisitOutcome::AcceptedFull,
                },
            };
            if matches!(outcome, VisitOutcome::SourceChanged(_)) {
                return Ok(outcome);
            }
            sink.finish(state.into_summary());
            Ok(outcome)
        })()
        .with_context(|| format!("reading claimed Claude session {}", input.session_id))
    }

    /// Verify the full prefix, restore [`ClaudeStreamState`], and parse
    /// the suffix. Recheck the file before publishing the summary.
    /// A linked fork, changed file or unfinished line prevents resume. Keep pending
    /// commands in the snapshot until the summary resolves them.
    pub fn visit_claimed_resumed(
        &self,
        input: &SessionInput,
        claim: &SourceClaim,
        resume: &StreamSnapshot,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<ResumedVisit> {
        (|| -> anyhow::Result<ResumedVisit> {
            anyhow::ensure!(
                resume.is_current(),
                "snapshot revision {} is not current",
                resume.revision
            );
            let RawSource::File(path) = &input.source else {
                anyhow::bail!("a claimed Claude source must be a file");
            };
            if input.fork_parent_session_id.is_some()
                || read_fork_meta(path).is_some_and(|meta| meta.is_fork)
            {
                // A newly linked parent can change ownership of earlier rows.
                // Let the caller discard its restored sink before a full pass.
                let outcome = if resume.resume.offset == 0 {
                    self.visit_claimed(input, claim, AppendOnlyGuarantee::Absent, cancel, sink)?
                } else {
                    VisitOutcome::SourceChanged(
                        crate::analysis::SourceChangedReason::ResumeTailMismatch,
                    )
                };
                return Ok(ResumedVisit {
                    outcome,
                    resume: None,
                });
            }
            let mut pinned = match PinnedSource::open_resumed_with_cancel(
                path,
                claim.clone(),
                &resume.resume,
                cancel,
            )? {
                Ok(pinned) => pinned,
                Err(reason) => {
                    return Ok(ResumedVisit {
                        outcome: VisitOutcome::SourceChanged(reason),
                        resume: None,
                    });
                }
            };
            let mut initial_state: ClaudeStreamState = postcard::from_bytes(&resume.adapter.0)
                .context("decoding Claude adapter snapshot")?;
            initial_state.session_id = input.session_id.clone();
            initial_state.source_format =
                input.source_format_or(crate::analysis::SourceFormat::ClaudeJsonl);
            if !is_root_input(input) {
                initial_state.retained_root.invalidate();
                initial_state.user_message_root.invalidate();
            }
            let state = self.visit_reader(
                BufReader::new(pinned.reader_from(resume.resume.offset, u64::MAX)),
                cancel,
                sink,
                &HashSet::new(),
                initial_state,
            )?;
            let outcome = match pinned.recheck_full()? {
                Some(reason) => VisitOutcome::SourceChanged(reason),
                None => VisitOutcome::AcceptedFull,
            };
            if matches!(outcome, VisitOutcome::SourceChanged(_)) {
                return Ok(ResumedVisit {
                    outcome,
                    resume: None,
                });
            }
            if !pinned.at_record_boundary() {
                sink.finish(state.into_summary());
                return Ok(ResumedVisit {
                    outcome,
                    resume: None,
                });
            }
            let adapter =
                postcard::to_allocvec(&state).context("encoding Claude adapter snapshot")?;
            let new_resume = pinned.resume_point()?;
            sink.finish(state.into_summary());
            Ok(ResumedVisit {
                outcome,
                resume: Some(AdapterResume {
                    point: new_resume,
                    adapter: crate::analysis::resume::AdapterSnapshot(adapter),
                }),
            })
        })()
        .with_context(|| format!("reading resumed Claude session {}", input.session_id))
    }

    /// Streams `reader` starting from `state`, so a resumed pass can carry
    /// forward the state a prior pass left off with. A first pass starts
    /// from `ClaudeStreamState::default()`. Returns the state at the end of
    /// the stream, not yet reduced to a [`SessionSummary`]: the caller
    /// decides whether to snapshot it before calling
    /// [`ClaudeStreamState::into_summary`].
    fn visit_reader(
        &self,
        reader: impl BufRead,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
        replayed_uuids: &HashSet<String>,
        mut state: ClaudeStreamState,
    ) -> anyhow::Result<ClaudeStreamState> {
        let mut reader = BoundedJsonlReader::new(reader);
        let mut retained_suffix_seam_pending = state.record_offset > 0;

        while let Some(record) = reader.next_record(cancel) {
            let record_index = state.record_offset;
            state.record_offset = state.record_offset.saturating_add(1);
            match record {
                FramedRecord::Skipped(skip) => match skip {
                    RecordSkip::Oversized { .. } | RecordSkip::IncompleteTail { .. } => {
                        state.scope.invalidate();
                        state.retained_root.invalidate();
                        state.user_message_root.invalidate();
                        sink.record(NormalizedRecord::Unusable(skip.partial_reason()));
                    }
                    RecordSkip::ReadFailed { index, kind } => {
                        anyhow::bail!("Claude record {index} read failed: {kind:?}");
                    }
                    RecordSkip::Cancelled { index } => {
                        anyhow::bail!("Claude record {index} read was cancelled");
                    }
                },
                FramedRecord::Complete { bytes, .. } => {
                    let index = record_index;
                    let record = std::str::from_utf8(bytes)
                        .context("Claude transcript record is not valid UTF-8")?;
                    let Ok(value) = serde_json::from_str::<Value>(record) else {
                        state.scope.invalidate();
                        state.retained_root.invalidate();
                        state.user_message_root.invalidate();
                        sink.record(NormalizedRecord::Unusable(
                            crate::analysis::framing::PartialReason::MalformedRecord,
                        ));
                        continue;
                    };

                    let previous_user_root_admitted =
                        state.user_message_root.admits(&state.session_id);
                    if retained_suffix_seam_pending {
                        retained_suffix_seam_pending = false;
                        if !state.retained_root.has_record(&value)
                            && !state.retained_root.has_known_seam(&value)
                        {
                            state.retained_root.invalidate();
                        }
                        if !state.user_message_root.has_record(&value)
                            && !state.user_message_root.has_known_seam(&value)
                        {
                            state.user_message_root.invalidate();
                        }
                    }

                    // A resumed session appends a replay of its
                    // post-compaction segment to the same file, each
                    // record with its original `uuid` and timestamp. A
                    // `uuid` already in `seen_uuids` marks a replayed
                    // record: skip it entirely and count it in
                    // `records_replayed`. Retained fingerprints also prove
                    // exact replay for bounded non-UUID identities.
                    // Insert every parseable `uuid`
                    // here, even one the fork-replay check below then
                    // skips, so a later duplicate of it is caught too.
                    if state.user_message_root.conflicting_record(&value) {
                        sink.native_admission_failure(crate::analysis::NativeAdmissionFailure {
                            source_format: state.source_format,
                            session_id: state.session_id.clone(),
                            position: ToolResultPosition::Jsonl {
                                record_index: index,
                                item_index: u32::MAX,
                            },
                            reason: ToolResultCompleteness::UnsafeIdentity,
                        });
                        state.user_message_root.invalidate();
                    }
                    if previous_user_root_admitted
                        && !state.user_message_root.has_record(&value)
                        && (value["sessionId"]
                            .as_str()
                            .is_some_and(|session| session != state.session_id)
                            || value["isSidechain"] == true
                            || value.get("agentId").is_some()
                            || (value.get("parentUuid").is_some()
                                && !state.user_message_root.has_known_seam(&value)))
                    {
                        sink.native_admission_failure(crate::analysis::NativeAdmissionFailure {
                            source_format: state.source_format,
                            session_id: state.session_id.clone(),
                            position: ToolResultPosition::Jsonl {
                                record_index: index,
                                item_index: u32::MAX,
                            },
                            reason: if value["sessionId"]
                                .as_str()
                                .is_some_and(|session| session != state.session_id)
                                || value["isSidechain"] == true
                                || value.get("agentId").is_some()
                            {
                                ToolResultCompleteness::UnsafeOwnership
                            } else {
                                ToolResultCompleteness::UnsafeOrder
                            },
                        });
                    }
                    let repeated_uuid = thread_identity_field(&value, "uuid")
                        .and_then(|uuid| parse_uuid_u128(&uuid))
                        .is_some_and(|uuid| !state.seen_uuids.insert(uuid));
                    if repeated_uuid || state.user_message_root.exact_record_replay(&value) {
                        state.retained_root.check_replay(&value);
                        state.user_message_root.check_replay(&value);
                        sink.record(NormalizedRecord::Observation(Box::new(
                            EvidenceObservation::ReplayedRecord,
                        )));
                        continue;
                    }

                    // A fork replays its parent's records with the parent's
                    // own `uuid` before it appends its own new records. The
                    // fork's first own request still carries this inherited
                    // prefix in its context window, so its context sources
                    // are real — but the inherited turns, tokens, and tool
                    // calls were the parent's work, not the fork's. Record
                    // the thread link first, so a later record's parent
                    // link still resolves, then mark the record inherited,
                    // then record only its context contribution. Do not
                    // record the metrics event, turn content, tool use,
                    // subagent spawn, timestamp, or usage.
                    if thread_identity_field(&value, "uuid")
                        .is_some_and(|uuid| replayed_uuids.contains(&uuid))
                    {
                        state.retained_root.invalidate();
                        state.user_message_root.invalidate();
                        if let Some(link) = thread_link_observation(&value) {
                            sink.record(NormalizedRecord::Observation(Box::new(link)));
                        }
                        sink.record(NormalizedRecord::Observation(Box::new(
                            EvidenceObservation::InheritedRecord,
                        )));
                        state.context.observe(&value);
                        for observation in skill_listing_observations(&value)
                            .into_iter()
                            .chain(skill_resource_observations(&value).into_iter().map(
                                |observation| match observation {
                                    EvidenceObservation::SkillInjection { name, .. } => {
                                        EvidenceObservation::SkillInjection {
                                            name,
                                            invoked: false,
                                        }
                                    }
                                    observation => observation,
                                },
                            ))
                            .chain(context_observations(&value))
                        {
                            sink.record(NormalizedRecord::Observation(Box::new(observation)));
                        }
                        continue;
                    }

                    state.scope.observe_record(&value);
                    state.retained_root.observe(&value);
                    state.user_message_root.observe_user_slot(&value);
                    if retained_root::is_compaction_boundary(&value)
                        || value["isCompactSummary"] == true
                    {
                        sink.tool_result_gap();
                    }
                    if state.user_message_root.admits(&state.session_id) {
                        emit_user_message(&value, index, &state.session_id, sink);
                    }
                    state.capture_native_tool_results(&value, index, sink);
                    if state.user_message_root.admits(&state.session_id)
                        && native_activity_record(&value)
                    {
                        crate::analysis::public_events::emit_activity(
                            sink,
                            state.source_format,
                            &state.session_id,
                            index,
                            value["uuid"].as_str().unwrap_or("message"),
                            value.get("timestamp").and_then(parse_ts),
                        );
                    }

                    // Emit the API-error observation before `observe_model`
                    // runs below, so the incident's model comes from the
                    // last real request, not from this error record's own
                    // synthetic `message.model`.
                    if let Some(observation) =
                        api_error_observation(&value, state.last_seen_model.as_deref())
                    {
                        sink.record(NormalizedRecord::Observation(Box::new(observation)));
                    }

                    state.context.observe(&value);
                    for observation in skill_listing_observations(&value)
                        .into_iter()
                        .chain(skill_resource_observations(&value))
                        .chain(evidence_observations(&value))
                    {
                        sink.record(NormalizedRecord::Observation(Box::new(observation)));
                    }
                    let has_skill_marker = record.contains(SKILL_BASE_MARKER);
                    let has_command_name = record.contains("<command-name>");
                    let text = (has_skill_marker || has_command_name).then(|| record_text(&value));
                    if has_skill_marker {
                        collect_skill_base_names_from_text(
                            text.as_deref().unwrap_or_default(),
                            &mut state.skill_base_names,
                        );
                    }

                    if is_claude_eventless(&value) {
                        if is_inert_recognized_eventless(&value) {
                            continue;
                        }
                        sink.record(NormalizedRecord::Observation(Box::new(
                            EvidenceObservation::UnrecognizedType {
                                discriminator: record_discriminator(&value),
                                inert: false,
                            },
                        )));
                        sink.record(NormalizedRecord::Unusable(
                            crate::analysis::framing::PartialReason::UnrecognizedRecordType,
                        ));
                        continue;
                    }

                    let Some(mut event) = parse_record(&value, RecordShape::Claude) else {
                        let allowlisted = is_recognized_eventless(&value);
                        let structurally_inert = if allowlisted {
                            is_inert_recognized_eventless(&value)
                        } else {
                            is_inert_unrecognized(&value)
                        };
                        // A known eventless record cannot own a late tool call.
                        // Other records fail closed when no parsed event owns the marker.
                        let inert = structurally_inert && (allowlisted || !has_command_name);
                        if !inert || !allowlisted {
                            sink.record(NormalizedRecord::Observation(Box::new(
                                crate::analysis::interface::EvidenceObservation::UnrecognizedType {
                                    discriminator: record_discriminator(&value),
                                    inert,
                                },
                            )));
                        }
                        if !inert {
                            sink.record(NormalizedRecord::Unusable(
                                crate::analysis::framing::PartialReason::UnrecognizedRecordType,
                            ));
                        }
                        continue;
                    };

                    // A user record can carry both user text and tool results.
                    // The shared parser reclassifies any record with a result
                    // block as a tool turn; Claude needs authority per block.
                    if value.get("type").and_then(Value::as_str) == Some("user")
                        && has_claude_user_text(&value)
                    {
                        event.role = crate::analysis::model::Role::User;
                    }

                    let link = event
                        .parent_uuid
                        .as_deref()
                        .or(event.logical_parent_uuid.as_deref());
                    event.thread_id = state.threads.resolve(event.uuid.as_deref(), link);
                    state.observe_model(event.model.as_deref());
                    state.dedup_usage(&mut event);
                    if event.role == crate::analysis::model::Role::Assistant
                        && value["type"] == "assistant"
                    {
                        event.missing_usage = [
                            "input_tokens",
                            "output_tokens",
                            "cache_read_input_tokens",
                            "cache_creation_input_tokens",
                        ]
                        .map(|key| value["message"]["usage"][key].as_u64().is_none());
                    }
                    if has_command_name {
                        let commands = command_names_in_text(text.as_deref().unwrap_or_default());
                        event.may_resolve_late_tool = commands.iter().any(|command| {
                            command_skill_name(command, &state.skill_base_names).is_some()
                                || !is_builtin_command(command)
                        });
                        event.late_tool_candidate_is_builtin = !commands.is_empty()
                            && commands.iter().all(|command| {
                                command_skill_name(command, &state.skill_base_names).is_none()
                                    && is_builtin_command(command)
                            });
                        state.pending_commands.push((state.ordinal, commands));
                    }
                    let mut content_parts = extract_content_parts(&value, event.role);
                    for part in &mut content_parts {
                        for binding in &mut part.metadata.bindings {
                            binding.native_record_id = value["uuid"].as_str().map(str::to_owned);
                        }
                    }
                    retained_root::set_user_authority(&value, &mut content_parts);
                    state
                        .retained_root
                        .bind_user_text(&value, &mut content_parts);
                    if value.get("planContent").is_some()
                        || ["isMeta", "isSynthetic", "isCompactSummary"]
                            .iter()
                            .any(|key| value.get(key) == Some(&Value::Bool(true)))
                    {
                        for part in &mut content_parts {
                            if part.kind == crate::analysis::interface::ContentKind::UserText {
                                part.authority =
                                    crate::analysis::interface::ContentAuthority::Unknown;
                            }
                        }
                    }
                    state
                        .tool_identities
                        .bind_parts(event.thread_id.as_deref(), &mut content_parts);
                    state.scope.capture(
                        &value,
                        event.thread_id.as_deref(),
                        &mut content_parts,
                        sink,
                    );
                    sink.record(NormalizedRecord::MetricsEvent(Box::new(event)));
                    if !content_parts.is_empty() {
                        sink.record(NormalizedRecord::TurnContent(Box::new(TurnContent {
                            parts: content_parts,
                        })));
                    }
                    state.ordinal += 1;
                }
            }
        }

        Ok(state)
    }
}

fn native_activity_record(record: &Value) -> bool {
    record["type"] == "assistant"
        || record["type"] == "user"
            && (retained_root::is_user_content(record)
                || record["message"]["content"]
                    .as_array()
                    .is_some_and(|parts| parts.iter().any(|part| part["type"] == "tool_result")))
}

fn emit_user_message(
    record: &Value,
    record_index: u64,
    session_id: &str,
    sink: &mut dyn RecordSink,
) {
    if !retained_root::is_user_content(record) {
        if record["type"] == "user"
            && record.pointer("/message/role").and_then(Value::as_str) == Some("user")
            && record["message"]["content"]
                .as_array()
                .is_none_or(|blocks| {
                    blocks.is_empty() || blocks.iter().any(|block| block["type"] != "tool_result")
                })
        {
            sink.tool_result_gap();
        }
        return;
    }
    let (texts, complete): (Vec<&str>, bool) = match &record["message"]["content"] {
        Value::String(text) => (vec![text], true),
        Value::Array(blocks) => (
            blocks
                .iter()
                .filter(|block| retained_root::is_user_text_block(block))
                .filter_map(|block| block["text"].as_str())
                .collect(),
            blocks.iter().all(|block| {
                retained_root::is_user_text_block(block) || block["type"] == "tool_result"
            }),
        ),
        _ => return,
    };
    if !complete {
        sink.tool_result_gap();
    }
    let content = texts
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            Some(UserMessagePart {
                item_index: u32::try_from(index).ok()?,
                native_part_id: None,
                text: text.to_owned(),
            })
        })
        .collect::<Option<Vec<_>>>();
    let Some(parts) = content else {
        sink.tool_result_gap();
        return;
    };
    let request = UserMessage {
        source_format: crate::analysis::SourceFormat::ClaudeJsonl,
        session_id: session_id.to_owned(),
        message_id: record["uuid"]
            .as_str()
            .expect("admitted record identity")
            .to_owned(),
        position: UserMessagePosition::Jsonl { record_index },
        origin: UserMessageOrigin::ClaudeUserContent,
        scope: UserMessageScope::MainSession,
        change: UserMessageChange::Present,
        completeness: if complete {
            UserMessageCompleteness::Complete
        } else {
            UserMessageCompleteness::Incomplete
        },
        parts,
        proof_revision: 2,
    };
    if request.is_bounded() {
        sink.user_message(request);
    } else {
        sink.tool_result_gap();
    }
}

const MAX_NATIVE_TOOL_CALLS: usize = 4096;
const MAX_NATIVE_TOOL_CALL_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
struct ClaudeStreamState {
    scope: scope::ClaudeScopeState,
    retained_root: retained_root::ClaudeRetainedRoot,
    user_message_root: retained_root::ClaudeRetainedRoot,
    #[serde(default)]
    tool_identities: crate::analysis::tool_identity::ToolIdentityMap,
    max_usage_by_message_id: HashMap<String, Usage>,
    context_window: Option<u64>,
    context_window_source: Option<ContextWindowSource>,
    first_model: Option<String>,
    best_priceable: Option<(String, f64)>,
    last_seen_model: Option<String>,
    skill_base_names: HashSet<String>,
    pending_commands: Vec<(usize, Vec<String>)>,
    ordinal: usize,
    context: ClaudeContextAccumulator,
    threads: ThreadResolver,
    /// Every uuid-bearing record's `uuid` seen so far this stream, parsed
    /// to a compact `u128`. Finds an in-file resume replay: a record whose
    /// `uuid` is already here is a replay and the parser skips it. Costs
    /// 16 bytes plus hash overhead per uuid-bearing record, kept for the
    /// life of the stream and carried in the resume snapshot.
    seen_uuids: HashSet<u128>,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    source_format: crate::analysis::SourceFormat,
    #[serde(default)]
    native_calls: HashMap<String, Option<ClaudeNativeCall>>,
    #[serde(default)]
    native_call_bytes: usize,
    record_offset: u64,
}

impl ClaudeStreamState {
    fn for_input(input: &SessionInput) -> Self {
        let mut state = Self {
            user_message_root: retained_root::ClaudeRetainedRoot::for_user_slot(),
            session_id: input.session_id.clone(),
            source_format: input.source_format_or(crate::analysis::SourceFormat::ClaudeJsonl),
            ..Self::default()
        };
        if !is_root_input(input) {
            state.retained_root.invalidate();
            state.user_message_root.invalidate();
        }
        state
    }

    fn capture_native_tool_results(
        &mut self,
        record: &Value,
        record_index: u64,
        sink: &mut dyn RecordSink,
    ) {
        self.capture_native_tool_results_with_public(record, record_index, sink, true);
    }

    fn capture_native_tool_results_with_public(
        &mut self,
        record: &Value,
        record_index: u64,
        sink: &mut dyn RecordSink,
        publish_public: bool,
    ) {
        let Some(blocks) = record.pointer("/message/content").and_then(Value::as_array) else {
            return;
        };
        let record_type = record["type"].as_str();
        let result_count = blocks
            .iter()
            .filter(|block| block["type"] == "tool_result")
            .count();
        let mut seen_calls = HashSet::new();
        let duplicate_calls: HashSet<_> = blocks
            .iter()
            .filter(|block| block["type"] == "tool_use")
            .filter_map(|block| block["id"].as_str())
            .filter(|id| !seen_calls.insert(*id))
            .collect();
        for (item_index, block) in blocks.iter().enumerate() {
            match block["type"].as_str() {
                Some("tool_use") if record_type == Some("assistant") => {
                    let (Some(call_id), Some(name)) = (
                        block["id"].as_str().filter(|id| !id.is_empty()),
                        block["name"].as_str().filter(|name| !name.is_empty()),
                    ) else {
                        continue;
                    };
                    if let Some(existing) = self.native_calls.get_mut(call_id) {
                        if let Some(call) = existing.take() {
                            self.native_call_bytes =
                                self.native_call_bytes.saturating_sub(call.retained_bytes);
                        }
                        continue;
                    }
                    if self.native_calls.len() >= MAX_NATIVE_TOOL_CALLS {
                        continue;
                    }
                    let record_id = record["uuid"].as_str().map(str::to_owned);
                    let arguments = block
                        .get("input")
                        .filter(|value| value.is_object())
                        .and_then(|value| serde_json::to_string(value).ok());
                    let facts = (record["version"] == "2.1.278" && record["entrypoint"] == "cli")
                        .then(|| {
                            let mut requester = crate::analysis::NativeRequestAttribution::observed(
                                None,
                                record["message"]["model"].as_str(),
                            );
                            requester.fast_mode = match record
                                .pointer("/message/usage/speed")
                                .and_then(Value::as_str)
                            {
                                Some("fast") => Some(true),
                                Some("standard") => Some(false),
                                _ => None,
                            };
                            crate::analysis::NativeToolFacts::for_call(
                                self.source_format,
                                name,
                                block.get("input"),
                                record["cwd"].as_str(),
                                requester,
                            )
                        });
                    let retained_bytes = name.len()
                        + record_id.as_ref().map_or(0, String::len)
                        + arguments.as_ref().map_or(0, String::len)
                        + facts
                            .as_ref()
                            .map_or(0, crate::analysis::NativeToolFacts::retained_bytes);
                    let total_bytes = call_id.len().saturating_add(retained_bytes);
                    if total_bytes
                        > MAX_NATIVE_TOOL_CALL_BYTES.saturating_sub(self.native_call_bytes)
                    {
                        continue;
                    }
                    self.native_call_bytes += total_bytes;
                    if publish_public
                        && let (Some(record_id), Some(input)) = (
                            record_id.as_ref(),
                            block.get("input").filter(|input| input.is_object()),
                        )
                    {
                        let unique = !duplicate_calls.contains(call_id);
                        let position = ToolResultPosition::Jsonl {
                            record_index,
                            item_index: item_index as u32,
                        };
                        sink.record(NormalizedRecord::PublicMessage(Box::new(
                            crate::analysis::PublicMessageObservation {
                                source_format: self.source_format,
                                session_id: self.session_id.clone(),
                                record_id: record_id.clone(),
                                part_id: Some(call_id.to_owned()),
                                call_id: Some(call_id.to_owned()),
                                position,
                                revision: record_index.saturating_add(1),
                                change: ToolResultChange::Update,
                                eligible: unique && self.user_message_root.admits(&self.session_id),
                                completeness: if unique {
                                    ToolResultCompleteness::Complete
                                } else {
                                    ToolResultCompleteness::UnsafeIdentity
                                },
                                context: Some(crate::analysis::NativeEventContext::pending(
                                    position,
                                    self.user_message_root.admits(&self.session_id),
                                )),
                                payload: crate::analysis::PublicMessagePayload::ToolCall {
                                    tool_name: name.to_owned(),
                                    input: Some(crate::analysis::NativeToolInput::Json(
                                        input.clone(),
                                    )),
                                    facts: facts.clone(),
                                    provider_executed: None,
                                },
                            },
                        )));
                    }
                    self.native_calls.insert(
                        call_id.to_owned(),
                        Some(ClaudeNativeCall {
                            record_id,
                            name: name.to_owned(),
                            arguments,
                            facts,
                            retained_bytes,
                        }),
                    );
                }
                Some("tool_result") if record_type == Some("user") => {
                    let call_id = block["tool_use_id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned);
                    let parent_id = record["parentUuid"].as_str();
                    let linked = call_id
                        .as_deref()
                        .and_then(|id| self.native_calls.get(id))
                        .and_then(Option::as_ref)
                        .filter(|call| {
                            call.record_id.as_deref().is_some()
                                && call.record_id.as_deref() == parent_id
                                && record
                                    .get("sourceToolUseID")
                                    .is_none_or(|value| value.as_str() == call_id.as_deref())
                                && record
                                    .get("sourceToolAssistantUUID")
                                    .is_none_or(|value| value.as_str() == call.record_id.as_deref())
                        });
                    let (content, content_complete) = claude_result_content(block.get("content"));
                    let complete = record["uuid"].as_str().is_some()
                        && call_id.is_some()
                        && linked.is_some()
                        && linked.is_some_and(|call| call.arguments.is_some())
                        && content_complete;
                    let arguments = linked
                        .and_then(|call| call.arguments.as_deref())
                        .and_then(|arguments| serde_json::from_str(arguments).ok());
                    let status = match block.get("is_error").and_then(Value::as_bool) {
                        Some(true) => ToolResultStatus::Error,
                        Some(false) => ToolResultStatus::Success,
                        None if linked.is_some_and(|call| call.name == "Read")
                            && result_count == 1
                            && arguments.as_ref().is_some_and(|input| {
                                native::completed_text_read(
                                    record,
                                    block,
                                    input,
                                    record.get("toolUseResult"),
                                )
                                .is_some()
                            }) =>
                        {
                            ToolResultStatus::Success
                        }
                        None => ToolResultStatus::Unknown,
                    };
                    sink.record(NormalizedRecord::ToolResult(Box::new(
                        ToolResultObservation {
                            facts: linked.and_then(|call| call.facts.clone()),
                            outcome: None,
                            provider_executed: None,
                            context: Some(crate::analysis::ToolResultContext::pending(
                                ToolResultPosition::Jsonl {
                                    record_index,
                                    item_index: u32::try_from(item_index).unwrap_or(u32::MAX),
                                },
                                self.user_message_root.admits(&self.session_id),
                            )),
                            source_format: self.source_format,
                            session_id: self.session_id.clone(),
                            record_id: record["uuid"].as_str().map(str::to_owned),
                            call_id,
                            result_id: block["id"].as_str().map(str::to_owned),
                            position: ToolResultPosition::Jsonl {
                                record_index,
                                item_index: u32::try_from(item_index).unwrap_or(u32::MAX),
                            },
                            revision: 1,
                            change: ToolResultChange::Update,
                            tool_name: linked.map(|call| call.name.clone()),
                            tool_category: linked.map(|call| {
                                crate::analysis::records::tool_call_from_input(
                                    &call.name,
                                    arguments.as_ref(),
                                )
                                .category
                            }),
                            arguments,
                            content,
                            status,
                            finality: true,
                            completeness: if complete {
                                ToolResultCompleteness::Complete
                            } else {
                                ToolResultCompleteness::Incomplete
                            },
                        },
                    )));
                }
                _ => {}
            }
        }
    }

    fn dedup_usage(&mut self, event: &mut NormalizedEvent) {
        let Some(id) = event.message_id.clone() else {
            return;
        };
        let current = event.usage;
        let previous = self
            .max_usage_by_message_id
            .get(&id)
            .copied()
            .unwrap_or_default();
        event.usage = Usage {
            input_tokens: current.input_tokens.saturating_sub(previous.input_tokens),
            output_tokens: current.output_tokens.saturating_sub(previous.output_tokens),
            cache_read_tokens: current
                .cache_read_tokens
                .saturating_sub(previous.cache_read_tokens),
            cache_creation_tokens: current
                .cache_creation_tokens
                .saturating_sub(previous.cache_creation_tokens),
            cache_creation_1h_tokens: current
                .cache_creation_1h_tokens
                .saturating_sub(previous.cache_creation_1h_tokens),
        };
        self.max_usage_by_message_id.insert(
            id,
            Usage {
                input_tokens: current.input_tokens.max(previous.input_tokens),
                output_tokens: current.output_tokens.max(previous.output_tokens),
                cache_read_tokens: current.cache_read_tokens.max(previous.cache_read_tokens),
                cache_creation_tokens: current
                    .cache_creation_tokens
                    .max(previous.cache_creation_tokens),
                cache_creation_1h_tokens: current
                    .cache_creation_1h_tokens
                    .max(previous.cache_creation_1h_tokens),
            },
        );
    }

    fn observe_model(&mut self, model: Option<&str>) {
        let Some(model) = model else {
            return;
        };
        if self.last_seen_model.as_deref() == Some(model) {
            return;
        }
        self.last_seen_model = Some(model.to_string());
        if let Some((window, source)) = model_context_window(model)
            && self.context_window.is_none_or(|current| window > current)
        {
            self.context_window = Some(window);
            self.context_window_source = Some(source);
        }
        if self.first_model.is_none() {
            self.first_model = Some(model.to_string());
        }
        if let Some(pricing) = crate::analysis::pricing::lookup_pricing(model) {
            let rank = pricing.input_cost_per_token + pricing.output_cost_per_token;
            if self
                .best_priceable
                .as_ref()
                .is_none_or(|(_, current_rank)| rank > *current_rank)
            {
                self.best_priceable = Some((model.to_string(), rank));
            }
        }
    }

    fn into_summary(self) -> SessionSummary {
        let (initial_context, skill_descriptions) = self
            .context
            .finish(crate::analysis::tool_catalog::embedded());
        let model = self
            .best_priceable
            .map(|(model, _)| model)
            .or(self.first_model);
        let mut late_tools = Vec::new();
        for (ordinal, commands) in self.pending_commands {
            for command in commands {
                if let Some(skill) = command_skill_name(&command, &self.skill_base_names) {
                    let mut call = ToolCall::new("skill");
                    call.detail = Some(skill);
                    late_tools.push((ordinal, call));
                }
            }
        }
        // A capped thread resolver means some records past the cap could not
        // be linked into their real thread: the same kind of attribution
        // loss the cache group's unresolved-parent-link check reports.
        let mut coverage_gaps = Vec::new();
        if self.threads.capped() || self.retained_root.has_gap() {
            coverage_gaps.push(PartialReason::AttributionIncomplete);
        }
        SessionSummary {
            accounting: None,
            cache_write_tokens_available: true,
            context_window: self.context_window,
            context_window_source: self
                .context_window_source
                .unwrap_or(ContextWindowSource::Inferred),
            model,
            provider_hints: Vec::new(),
            started_at_ms: None,
            coverage_gaps,
            late_tools,
            initial_context,
            skill_descriptions,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClaudeNativeCall {
    record_id: Option<String>,
    name: String,
    arguments: Option<String>,
    facts: Option<crate::analysis::NativeToolFacts>,
    retained_bytes: usize,
}

fn claude_result_content(content: Option<&Value>) -> (Option<String>, bool) {
    match content {
        Some(Value::String(text)) => (Some(text.clone()), true),
        Some(Value::Array(blocks)) => {
            let mut text = String::new();
            let mut complete = true;
            for block in blocks {
                if block["type"].as_str() == Some("text") {
                    if let Some(part) = block["text"].as_str() {
                        text.push_str(part);
                    } else {
                        complete = false;
                    }
                } else {
                    complete = false;
                }
            }
            (Some(text), complete)
        }
        _ => (None, false),
    }
}

fn is_root_input(input: &SessionInput) -> bool {
    input.fork_parent_session_id.is_none()
        && !matches!(&input.source, RawSource::File(path) if is_subagent_path(path))
}

fn is_builtin_command(command: &str) -> bool {
    const BUILTINS: &[&str] = &[
        "clear",
        "compact",
        "context",
        "cost",
        "doctor",
        "exit",
        "export",
        "help",
        "hooks",
        "ide",
        "init",
        "login",
        "logout",
        "mcp",
        "memory",
        "model",
        "permissions",
        "plugin",
        "privacy-settings",
        "release-notes",
        "remote-control",
        "rename",
        "resume",
        "review",
        "security-review",
        "stats",
        "status",
        "statusline",
        "terminal-setup",
        "upgrade",
        "vim",
    ];
    BUILTINS
        .iter()
        .any(|builtin| command.eq_ignore_ascii_case(builtin))
}

/// The context window and its source for a Claude model id. Resolution order:
/// an explicit window tag (`[1m]`, `[200k]`) beats the built-in catalogue.
/// An unrecognized id (no tag, no catalogue match) returns `None`; the
/// caller then infers the window from the 200k-plus-peak-bump fallback.
fn model_context_window(model: &str) -> Option<(u64, ContextWindowSource)> {
    let lower = model.to_ascii_lowercase();
    if let Some(open) = lower.find('[') {
        let tag = lower[open + 1..].trim_end_matches(']');
        match tag {
            "1m" => return Some((1_000_000, ContextWindowSource::Tagged)),
            "200k" => return Some((200_000, ContextWindowSource::Tagged)),
            // An unrecognized tag falls through to the catalogue on the
            // stripped id, below.
            _ => {}
        }
    }
    let stripped = crate::analysis::pricing::strip_window_tag(&lower);
    catalogued_context_window(stripped).map(|window| (window, ContextWindowSource::Catalogued))
}

/// True when `segments` contains `pattern` as a contiguous run. Segment
/// equality (not substring) keeps `opus-4-1` from matching `opus-4-10`.
fn has_segment_run(segments: &[&str], pattern: &[&str]) -> bool {
    !pattern.is_empty()
        && segments.len() >= pattern.len()
        && segments
            .windows(pattern.len())
            .any(|window| window == pattern)
}

/// True when `segments` holds `prefix` immediately followed by one 8-digit
/// segment, such as `["opus", "4", "20250514"]` — the date suffix on an
/// undated model family like Opus 4.0.
fn has_prefix_then_date(segments: &[&str], prefix: &[&str]) -> bool {
    segments.windows(prefix.len() + 1).any(|window| {
        window[..prefix.len()] == *prefix
            && window[prefix.len()].len() == 8
            && window[prefix.len()]
                .bytes()
                .all(|byte| byte.is_ascii_digit())
    })
}

/// The context window for a recognized Claude model family, matched on the
/// lower-cased, tag-stripped model id's dash-delimited segments. Unknown
/// model ids return `None` rather than inheriting a misleading guess.
fn catalogued_context_window(model: &str) -> Option<u64> {
    let segments: Vec<&str> = model.split('-').collect();
    let has = |pattern: &[&str]| has_segment_run(&segments, pattern);

    const ONE_MILLION: &[&[&str]] = &[
        &["opus", "5"],
        &["mythos", "5"],
        &["fable", "5"],
        &["sonnet", "5"],
        &["opus", "4", "6"],
        &["opus", "4", "7"],
        &["opus", "4", "8"],
        &["opus", "4", "9"],
        &["sonnet", "4", "5"],
        &["sonnet", "4", "6"],
        &["sonnet", "4", "7"],
        &["sonnet", "4", "8"],
        &["sonnet", "4", "9"],
    ];
    if ONE_MILLION.iter().any(|pattern| has(pattern)) {
        return Some(1_000_000);
    }

    const TWO_HUNDRED_K: &[&[&str]] = &[
        &["opus", "4", "0"],
        &["opus", "4", "1"],
        &["sonnet", "4", "0"],
    ];
    let is_200k = TWO_HUNDRED_K.iter().any(|pattern| has(pattern))
        || has_prefix_then_date(&segments, &["opus", "4"])
        || has_prefix_then_date(&segments, &["sonnet", "4"])
        || segments.contains(&"haiku")
        || has(&["claude", "3"]);
    is_200k.then_some(200_000)
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::io::{self, BufReader, Error, Read, Seek, SeekFrom, Write};
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::analysis::evidence::{EvidenceSource, SourceCapabilities, SourceKind};
    use crate::analysis::evidence_sink::{EvidenceResumeState, SessionEvidenceAccumulator};
    use crate::analysis::metrics_sink::SessionMetricsAccumulator;
    use crate::analysis::resume::EvidenceSnapshot;
    use crate::analysis::source_validity::ResumePoint;
    use crate::analysis::{PartialReason, RESUME_SNAPSHOT_REVISION, RecordCoverage};
    use crate::discovery::source_version::head_hash_of;
    use crate::discovery::{FingerprintInputs, SourceStat};
    use tempfile::TempDir;

    const FIRST_RECORD: &str = concat!(
        r#"{"type":"assistant","timestamp":"2024-06-01T12:00:00Z","message":{"role":"assistant","content":[{"type":"text","text":"first"}]}}"#,
        "\n",
    );
    const SECOND_RECORD: &str = concat!(
        r#"{"type":"assistant","timestamp":"2024-06-01T12:01:00Z","message":{"role":"assistant","content":[{"type":"text","text":"second"}]}}"#,
        "\n",
    );

    #[test]
    fn native_tool_call_state_is_bounded_and_duplicate_ids_become_ambiguous() {
        struct Discard;
        impl RecordSink for Discard {
            fn record(&mut self, _record: NormalizedRecord) {}
            fn finish(&mut self, _summary: SessionSummary) {}
        }

        let mut state = ClaudeStreamState::default();
        let mut sink = Discard;
        for index in 0..MAX_NATIVE_TOOL_CALLS + 1 {
            let record = serde_json::json!({
                "type":"assistant", "uuid":format!("message-{index}"),
                "message":{"content":[{"type":"tool_use","id":format!("call-{index}"),
                    "name":"Bash","input":{"command":"true"}}]}
            });
            state.capture_native_tool_results(&record, index as u64, &mut sink);
        }
        assert_eq!(state.native_calls.len(), MAX_NATIVE_TOOL_CALLS);
        assert!(state.native_call_bytes <= MAX_NATIVE_TOOL_CALL_BYTES);

        let duplicate = serde_json::json!({
            "type":"assistant", "uuid":"message-duplicate",
            "message":{"content":[{"type":"tool_use","id":"call-0",
                "name":"Bash","input":{"command":"false"}}]}
        });
        state.capture_native_tool_results(&duplicate, 5000, &mut sink);
        assert!(state.native_calls["call-0"].is_none());
        assert!(state.native_call_bytes <= MAX_NATIVE_TOOL_CALL_BYTES);
    }

    fn file_input(path: &Path) -> SessionInput {
        SessionInput {
            agent: "claude".to_string(),
            session_id: "claimed-session".to_string(),
            source: RawSource::File(path.to_path_buf()),
            fork_parent_session_id: None,
            source_format: Default::default(),
        }
    }

    fn claim_for_path(path: &Path) -> SourceClaim {
        let file = File::open(path).expect("open source for claim");
        let stat = SourceStat::from_open_std_file(&file).expect("stat source for claim");
        let bytes = std::fs::read(path).expect("read source for claim");
        SourceClaim::from_fingerprint_inputs(&FingerprintInputs {
            stat,
            head_hash: Some(head_hash_of(&bytes)),
        })
    }

    fn write_source(directory: &TempDir, bytes: &[u8]) -> std::path::PathBuf {
        let path = directory.path().join("session.jsonl");
        std::fs::write(&path, bytes).expect("write source");
        path
    }

    fn retained_user_record(uuid: &str, parent: serde_json::Value) -> String {
        serde_json::json!({
            "type": "user",
            "version": "2.1.278",
            "entrypoint": "cli",
            "sessionId": "claimed-session",
            "isSidechain": false,
            "uuid": uuid,
            "parentUuid": parent,
            "origin": {"kind": "human"},
            "promptSource": "typed",
            "turnOrigin": "human",
            "message": {"role": "user", "content": format!("Request {uuid}.")}
        })
        .to_string()
            + "\n"
    }

    #[test]
    fn a_disconnected_first_retained_record_invalidates_the_suffix_root() {
        struct Discard;
        impl RecordSink for Discard {
            fn record(&mut self, _record: NormalizedRecord) {}
            fn finish(&mut self, _summary: SessionSummary) {}
        }

        let input = SessionInput {
            agent: "claude".to_owned(),
            session_id: "claimed-session".to_owned(),
            source: RawSource::Jsonl(String::new()),
            fork_parent_session_id: None,
            source_format: Default::default(),
        };
        let first = retained_user_record("root", serde_json::Value::Null);
        let mut state = ClaudeStreamState::for_input(&input);
        let mut sink = Discard;
        state = ClaudeSessionReader
            .visit_reader(
                BufReader::new(Cursor::new(first.as_bytes())),
                &|| false,
                &mut sink,
                &HashSet::new(),
                state,
            )
            .expect("prefix must parse");
        assert!(state.retained_root.admits("claimed-session"));

        let disconnected = retained_user_record("disconnected", serde_json::Value::Null);
        state = ClaudeSessionReader
            .visit_reader(
                BufReader::new(Cursor::new(disconnected.as_bytes())),
                &|| false,
                &mut sink,
                &HashSet::new(),
                state,
            )
            .expect("suffix must parse");

        assert!(!state.retained_root.admits("claimed-session"));
        assert!(!state.user_message_root.admits("claimed-session"));
    }

    #[test]
    fn a_full_file_still_admits_a_connected_retained_root() {
        struct Discard;
        impl RecordSink for Discard {
            fn record(&mut self, _record: NormalizedRecord) {}
            fn finish(&mut self, _summary: SessionSummary) {}
        }

        let input = SessionInput {
            agent: "claude".to_owned(),
            session_id: "claimed-session".to_owned(),
            source: RawSource::Jsonl(String::new()),
            fork_parent_session_id: None,
            source_format: Default::default(),
        };
        let source = format!(
            "{}{}",
            retained_user_record("root", serde_json::Value::Null),
            retained_user_record("child", serde_json::Value::String("root".to_owned()))
        );
        let mut sink = Discard;
        let state = ClaudeSessionReader
            .visit_reader(
                BufReader::new(Cursor::new(source.as_bytes())),
                &|| false,
                &mut sink,
                &HashSet::new(),
                ClaudeStreamState::for_input(&input),
            )
            .expect("full file must parse");

        assert!(state.retained_root.admits("claimed-session"));
        assert!(state.user_message_root.admits("claimed-session"));
    }

    #[test]
    fn a_record_whose_newline_is_past_the_boundary_is_not_committed() {
        let directory = TempDir::new().expect("tempdir");
        let split = SECOND_RECORD.len() / 2;
        let generation = [FIRST_RECORD.as_bytes(), &SECOND_RECORD.as_bytes()[..split]].concat();
        let path = write_source(&directory, &generation);
        let claim = claim_for_path(&path);
        OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open source for append")
            .write_all(&SECOND_RECORD.as_bytes()[split..])
            .expect("complete second record");
        let input = file_input(&path);
        let mut collector = SessionCollector::new("claude", "claimed-session");

        let outcome = ClaudeSessionReader
            .visit_claimed(
                &input,
                &claim,
                AppendOnlyGuarantee::Evidenced,
                &|| false,
                &mut collector,
            )
            .expect("visit claimed prefix");

        assert_eq!(
            outcome,
            VisitOutcome::AcceptedPrefix {
                boundary: claim.boundary,
            }
        );
        assert_eq!(collector.coverage(), RecordCoverage::Partial);
        assert_eq!(
            collector.partial_reasons(),
            &std::collections::BTreeSet::from([PartialReason::IncompleteTail])
        );
        assert_eq!(
            collector
                .into_session()
                .expect("accepted prefix must publish")
                .events
                .len(),
            1
        );
    }

    #[test]
    fn a_source_changed_read_cannot_publish() {
        let directory = TempDir::new().expect("tempdir");
        let source = [FIRST_RECORD.as_bytes(), SECOND_RECORD.as_bytes()].concat();
        let path = write_source(&directory, &source);
        let claim = claim_for_path(&path);
        let input = file_input(&path);
        let mut sink = HeadMutatingSink::new(&path);

        let outcome = ClaudeSessionReader
            .visit_claimed(
                &input,
                &claim,
                AppendOnlyGuarantee::Evidenced,
                &|| false,
                &mut sink,
            )
            .expect("visit changed source");

        assert_eq!(
            outcome,
            VisitOutcome::SourceChanged(crate::analysis::SourceChangedReason::HeadRegionMismatch)
        );
        assert!(sink.collector.into_session().is_err());
    }

    #[test]
    fn a_cancelled_claimed_read_does_not_finish_the_sink() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, FIRST_RECORD.as_bytes());
        let claim = claim_for_path(&path);
        let input = file_input(&path);
        let mut collector = SessionCollector::new("claude", "claimed-session");

        let result = ClaudeSessionReader.visit_claimed(
            &input,
            &claim,
            AppendOnlyGuarantee::Absent,
            &|| true,
            &mut collector,
        );

        assert!(result.is_err());
        assert!(collector.into_session().is_err());
    }

    #[test]
    fn an_accepted_prefix_publishes_its_records() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, FIRST_RECORD.as_bytes());
        let claim = claim_for_path(&path);
        let input = file_input(&path);
        let mut collector = SessionCollector::new("claude", "claimed-session");

        let outcome = ClaudeSessionReader
            .visit_claimed(
                &input,
                &claim,
                AppendOnlyGuarantee::Evidenced,
                &|| false,
                &mut collector,
            )
            .expect("visit stable prefix");

        assert_eq!(
            outcome,
            VisitOutcome::AcceptedPrefix {
                boundary: claim.boundary,
            }
        );
        assert_eq!(
            collector
                .into_session()
                .expect("accepted prefix must publish")
                .events
                .len(),
            1
        );
    }

    /// A full [`StreamSnapshot`] around `resume` (the adapter's own half),
    /// with fresh metrics/evidence/index state. These tests exercise only
    /// the adapter's own offset and tail-hash behavior through
    /// [`SessionCollector`], a sink with no `snapshot` of its own — unlike
    /// [`crate::analysis::evidence_sink::CompositeSink::snapshot`], which a
    /// production caller uses to carry real metrics and evidence state
    /// forward.
    fn snapshot_from(resume: AdapterResume) -> StreamSnapshot {
        let evidence = SessionEvidenceAccumulator::new(EvidenceSource {
            agent: "claude".to_owned(),
            session_id: "claimed-session".to_owned(),
            kind: SourceKind::Jsonl,
            capabilities: SourceCapabilities::claude(),
        });
        StreamSnapshot {
            revision: RESUME_SNAPSHOT_REVISION,
            resume: resume.point,
            adapter: resume.adapter,
            metrics: SessionMetricsAccumulator::new("claude", "claimed-session"),
            evidence: EvidenceSnapshot {
                record: evidence.coverage_record(),
                resume: EvidenceResumeState::default(),
            },
            next_turn_index: 0,
            tool_result_observations_json: Vec::new(),
            native_tool_result_conflicts: Vec::new(),
            tool_result_observations_complete: true,
            user_messages_json: Vec::new(),
            user_message_conflicts: Vec::new(),
            user_messages_complete: true,
            native_evidence_json: Vec::new(),
            native_evidence_complete: true,
            native_admission_failure_json: None,
        }
    }

    /// A snapshot at offset zero, ready to resume a whole file from its
    /// start: [`PinnedSource::open_resumed`]'s offset-zero case.
    fn fresh_snapshot() -> StreamSnapshot {
        snapshot_from(AdapterResume {
            point: ResumePoint::default(),
            adapter: ClaudeSessionReader::empty_adapter_snapshot(),
        })
    }

    #[test]
    fn a_resumed_read_from_offset_zero_matches_a_full_read() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, FIRST_RECORD.as_bytes());
        let claim = claim_for_path(&path);
        let input = file_input(&path);
        let mut collector = SessionCollector::new("claude", "claimed-session");

        let visit = ClaudeSessionReader
            .visit_claimed_resumed(&input, &claim, &fresh_snapshot(), &|| false, &mut collector)
            .expect("resumed visit of a fresh file");

        assert_eq!(visit.outcome, VisitOutcome::AcceptedFull);
        let resume = visit.resume.expect("a settled pass carries a resume");
        assert_eq!(resume.point.offset, FIRST_RECORD.len() as u64);
        assert_eq!(
            collector
                .into_session()
                .expect("resumed read must publish")
                .events
                .len(),
            1
        );
    }

    #[test]
    fn a_second_resumed_read_continues_from_the_first_snapshot() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, FIRST_RECORD.as_bytes());
        let input = file_input(&path);
        let mut first_pass = SessionCollector::new("claude", "claimed-session");
        let first_claim = claim_for_path(&path);
        let first_visit = ClaudeSessionReader
            .visit_claimed_resumed(
                &input,
                &first_claim,
                &fresh_snapshot(),
                &|| false,
                &mut first_pass,
            )
            .expect("first resumed visit");
        let resume = first_visit.resume.expect("a settled pass carries a resume");
        let snapshot = snapshot_from(resume);

        OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open source for append")
            .write_all(SECOND_RECORD.as_bytes())
            .expect("append second record");
        let second_claim = claim_for_path(&path);
        let mut second_pass = SessionCollector::new("claude", "claimed-session");

        let second_visit = ClaudeSessionReader
            .visit_claimed_resumed(
                &input,
                &second_claim,
                &snapshot,
                &|| false,
                &mut second_pass,
            )
            .expect("second resumed visit");

        assert_eq!(second_visit.outcome, VisitOutcome::AcceptedFull);
        assert_eq!(
            second_pass
                .into_session()
                .expect("resumed read must publish")
                .events
                .len(),
            1,
            "the resumed pass reads only the newly appended record"
        );
    }

    #[test]
    fn a_rewritten_tail_fails_a_resumed_read_without_a_snapshot() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, FIRST_RECORD.as_bytes());
        let input = file_input(&path);
        let first_claim = claim_for_path(&path);
        let mut first_pass = SessionCollector::new("claude", "claimed-session");
        let first_visit = ClaudeSessionReader
            .visit_claimed_resumed(
                &input,
                &first_claim,
                &fresh_snapshot(),
                &|| false,
                &mut first_pass,
            )
            .expect("first resumed visit");
        let resume = first_visit.resume.expect("a settled pass carries a resume");
        let snapshot = snapshot_from(resume);

        // Same identity, a rewritten tail: the old snapshot's offset now
        // points past a rewritten byte instead of an append. Re-claiming
        // against the rewritten content isolates that check from the
        // unrelated head-region check `open_resumed` also runs.
        std::fs::write(&path, SECOND_RECORD.as_bytes()).expect("rewrite source");
        let rewritten_claim = claim_for_path(&path);
        let mut second_pass = SessionCollector::new("claude", "claimed-session");

        let visit = ClaudeSessionReader
            .visit_claimed_resumed(
                &input,
                &rewritten_claim,
                &snapshot,
                &|| false,
                &mut second_pass,
            )
            .expect("resumed visit of a rewritten source");

        assert_eq!(
            visit.outcome,
            VisitOutcome::SourceChanged(crate::analysis::SourceChangedReason::ResumeTailMismatch)
        );
        assert!(visit.resume.is_none());
        assert!(second_pass.into_session().is_err());
    }

    #[test]
    fn a_stale_snapshot_revision_is_rejected() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, FIRST_RECORD.as_bytes());
        let claim = claim_for_path(&path);
        let input = file_input(&path);
        let mut collector = SessionCollector::new("claude", "claimed-session");
        let mut snapshot = fresh_snapshot();
        snapshot.revision = RESUME_SNAPSHOT_REVISION - 1;

        let result = ClaudeSessionReader.visit_claimed_resumed(
            &input,
            &claim,
            &snapshot,
            &|| false,
            &mut collector,
        );

        assert!(result.is_err());
    }

    #[test]
    fn a_plain_claude_read_reports_unvalidated() {
        let input = SessionInput {
            agent: "claude".to_string(),
            session_id: "plain-session".to_string(),
            source: RawSource::Jsonl(FIRST_RECORD.to_string()),
            fork_parent_session_id: None,
            source_format: Default::default(),
        };
        let mut sink = CountingSink::default();

        let outcome = ClaudeSessionReader
            .visit(&input, &mut sink)
            .expect("visit plain source");

        assert_eq!(outcome, VisitOutcome::Unvalidated);
        assert_eq!(sink.finishes, 1);
    }

    #[test]
    fn content_capture_maps_text_thinking_tool_use_and_tool_result() {
        use crate::analysis::interface::ContentKind;

        let assistant_record = serde_json::json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "hello there"},
                    {"type": "thinking", "thinking": "pondering"},
                    {"type": "tool_use", "name": "Bash", "input": {"command": "ls"}},
                ]
            }
        })
        .to_string();
        let tool_result_record = serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]
            }
        })
        .to_string();
        let input = SessionInput {
            agent: "claude".to_string(),
            session_id: "content-session".to_string(),
            source: RawSource::Jsonl(format!("{assistant_record}\n{tool_result_record}\n")),
            fork_parent_session_id: None,
            source_format: Default::default(),
        };
        let mut sink = ContentCapturingSink::default();

        ClaudeSessionReader
            .visit(&input, &mut sink)
            .expect("visit content session");

        assert_eq!(sink.contents.len(), 2, "one TurnContent per turn");
        let assistant_parts = &sink.contents[0].parts;
        assert_eq!(assistant_parts.len(), 3);
        assert_eq!(assistant_parts[0].kind, ContentKind::AssistantText);
        assert_eq!(assistant_parts[0].text, "hello there");
        assert_eq!(assistant_parts[1].kind, ContentKind::Thinking);
        assert_eq!(assistant_parts[1].text, "pondering");
        assert_eq!(assistant_parts[2].kind, ContentKind::ToolInput);
        assert_eq!(assistant_parts[2].text, r#"{"command":"ls"}"#);

        let tool_result_parts = &sink.contents[1].parts;
        assert_eq!(tool_result_parts.len(), 1);
        assert_eq!(tool_result_parts[0].kind, ContentKind::ToolResult);
        assert_eq!(tool_result_parts[0].text, "ok");
    }

    #[test]
    fn a_mid_stream_read_failure_omits_the_whole_session() {
        let source = b"{\"type\":\"assistant\",\"message\":{\"id\":\"first\",\"role\":\"assistant\",\"content\":[]}}\n";
        let reader = BufReader::new(DataThenError::new(source));
        let mut collector = SessionCollector::new("claude", "read-failure");
        let result = ClaudeSessionReader.visit_reader(
            reader,
            &|| false,
            &mut collector,
            &HashSet::new(),
            ClaudeStreamState::default(),
        );
        assert!(result.is_err());
    }

    struct HeadMutatingSink {
        collector: SessionCollector,
        path: std::path::PathBuf,
        mutated: bool,
    }

    impl HeadMutatingSink {
        fn new(path: &Path) -> Self {
            Self {
                collector: SessionCollector::new("claude", "claimed-session"),
                path: path.to_path_buf(),
                mutated: false,
            }
        }
    }

    impl RecordSink for HeadMutatingSink {
        fn record(&mut self, record: NormalizedRecord) {
            if !self.mutated {
                let mut file = OpenOptions::new()
                    .write(true)
                    .open(&self.path)
                    .expect("open source for mutation");
                file.seek(SeekFrom::Start(0)).expect("seek source head");
                file.write_all(b"[").expect("rewrite source head");
                file.sync_all().expect("sync source mutation");
                self.mutated = true;
            }
            self.collector.record(record);
        }

        fn finish(&mut self, summary: SessionSummary) {
            self.collector.finish(summary);
        }
    }

    #[derive(Default)]
    struct CountingSink {
        finishes: usize,
    }

    impl RecordSink for CountingSink {
        fn record(&mut self, _record: NormalizedRecord) {}

        fn finish(&mut self, _summary: SessionSummary) {
            self.finishes += 1;
        }
    }

    #[derive(Default)]
    struct OrderedRecordSink {
        records: Vec<NormalizedRecord>,
    }

    impl RecordSink for OrderedRecordSink {
        fn record(&mut self, record: NormalizedRecord) {
            self.records.push(record);
        }

        fn finish(&mut self, _summary: SessionSummary) {}
    }

    /// Collects every `TurnContent` record a visit emits, in order.
    #[derive(Default)]
    struct ContentCapturingSink {
        contents: Vec<TurnContent>,
    }

    impl RecordSink for ContentCapturingSink {
        fn record(&mut self, record: NormalizedRecord) {
            if let NormalizedRecord::TurnContent(content) = record {
                self.contents.push(*content);
            }
        }

        fn finish(&mut self, _summary: SessionSummary) {}
    }

    /// Collects every record kind a visit emits, for tests that must see
    /// events, turn content, and observations together.
    #[derive(Default)]
    struct RecordingSink {
        events: Vec<NormalizedEvent>,
        turn_contents: usize,
        replayed_records: usize,
    }

    impl RecordSink for RecordingSink {
        fn record(&mut self, record: NormalizedRecord) {
            match record {
                NormalizedRecord::MetricsEvent(event) => self.events.push(*event),
                NormalizedRecord::TurnContent(_) => self.turn_contents += 1,
                NormalizedRecord::ToolResult(_)
                | NormalizedRecord::PublicMessage(_)
                | NormalizedRecord::ResponseCycle(_) => {}
                NormalizedRecord::Observation(observation) => {
                    if matches!(*observation, EvidenceObservation::ReplayedRecord) {
                        self.replayed_records += 1;
                    }
                }
                NormalizedRecord::Unusable(_) => {}
            }
        }

        fn finish(&mut self, _summary: SessionSummary) {}
    }

    struct DataThenError {
        data: Vec<u8>,
        returned_data: bool,
    }

    impl DataThenError {
        fn new(data: &[u8]) -> Self {
            Self {
                data: data.to_vec(),
                returned_data: false,
            }
        }
    }

    #[test]
    fn builtin_commands_do_not_reserve_late_metric_candidates() {
        assert!(is_builtin_command("clear"));
        assert!(is_builtin_command("COMPACT"));
        assert!(is_builtin_command("model"));
        assert!(!is_builtin_command("orbit-tracker"));
    }

    #[test]
    fn skill_injection_requires_a_known_record_structure_and_document() {
        use serde_json::json;
        for value in [
            json!({"type":"assistant","isMeta":true,"message":{"content":"Base directory for this skill: /synthetic/review\nInstructions."}}),
            json!({"type":"user","message":{"content":"Base directory for this skill: /synthetic/review\nInstructions."}}),
            json!({"type":"user","isMeta":true,"message":{"content":"Quoted marker: Base directory for this skill: /synthetic/review\nInstructions."}}),
            json!({"type":"user","isMeta":true,"message":{"content":"Base directory for this skill: /synthetic/review"}}),
            json!({"type":"attachment","attachment":{"type":"invoked_skills","skills":[{"name":"plugin:review","path":"plugin:review"}]}}),
            json!({"type":"attachment","attachment":{"type":"invoked_skills","skills":[{"name":"plugin:review","path":"plugin:review","content":" "}]}}),
            json!({"type":"attachment","attachment":{"type":"dynamic_skill","skillNames":["plugin:review"]}}),
            json!({"type":"assistant","attachment":{"type":"invoked_skills","skills":[{"name":"plugin:review","path":"plugin:review","content":"Instructions."}]}}),
        ] {
            assert!(skill_resource_observations(&value).is_empty(), "{value}");
        }
    }

    impl Read for DataThenError {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if !self.returned_data {
                let count = output.len().min(self.data.len());
                output[..count].copy_from_slice(&self.data[..count]);
                self.returned_data = true;
                return Ok(count);
            }

            Err(Error::other("synthetic read failure"))
        }
    }

    #[test]
    fn skill_base_name_from_path_takes_dir_or_skill_md_parent() {
        assert_eq!(
            skill_base_name_from_path("/home/avery/.claude/skills/grill-me"),
            Some("grill-me".to_string())
        );
        assert_eq!(
            skill_base_name_from_path("/home/avery/.claude/skills/code-review/SKILL.md"),
            Some("code-review".to_string())
        );
        // Windows separators.
        assert_eq!(
            skill_base_name_from_path("C:\\u\\.claude\\skills\\plan"),
            Some("plan".to_string())
        );
    }

    #[test]
    fn command_names_in_text_extracts_and_strips_slash() {
        let text = "<command-message>code-review</command-message>\n\
                    <command-name>/code-review</command-name>\n\
                    <command-args>changelist</command-args>";
        assert_eq!(command_names_in_text(text), vec!["code-review".to_string()]);
        assert_eq!(command_names_in_text("no tags here"), Vec::<String>::new());
    }

    #[test]
    fn command_skill_name_matches_directly_and_via_plugin_namespace() {
        let names: HashSet<String> = ["frontend-design".to_string(), "code-review".to_string()]
            .into_iter()
            .collect();
        // Direct hit.
        assert_eq!(
            command_skill_name("code-review", &names),
            Some("code-review".to_string())
        );
        // The directory match does not remove the command's namespace.
        assert_eq!(
            command_skill_name("frontend-design:frontend-design", &names),
            Some("frontend-design:frontend-design".to_string())
        );
        // A command that didn't run as a skill is rejected (no base-dir marker).
        assert_eq!(command_skill_name("clear", &names), None);
    }

    #[test]
    fn claude_tool_result_user_record_is_a_tool_event() {
        let result = serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]
            }
        });
        let prompt = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": "go"}]}
        });
        assert_eq!(
            parse_record(&result, RecordShape::Claude).unwrap().role,
            crate::analysis::model::Role::Tool
        );
        assert_eq!(
            parse_record(&prompt, RecordShape::Claude).unwrap().role,
            crate::analysis::model::Role::User
        );
    }

    #[test]
    fn message_usage_speed_is_parsed() {
        let record = serde_json::json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "usage": {"input_tokens": 10, "output_tokens": 5, "speed": "fast"}
            }
        });
        let ev = parse_record(&record, RecordShape::Claude).expect("record should parse");
        assert_eq!(ev.speed.as_deref(), Some("fast"));
    }

    #[test]
    fn top_level_speed_is_parsed_when_usage_carries_none() {
        let record = serde_json::json!({
            "type": "assistant",
            "message": {"role": "assistant", "usage": {"input_tokens": 10}},
            "speed": "standard"
        });
        let ev = parse_record(&record, RecordShape::Claude).expect("record should parse");
        assert_eq!(ev.speed.as_deref(), Some("standard"));
    }

    #[test]
    fn missing_speed_leaves_it_none() {
        let record = serde_json::json!({
            "type": "assistant",
            "message": {"role": "assistant", "usage": {"input_tokens": 10}}
        });
        let ev = parse_record(&record, RecordShape::Claude).expect("record should parse");
        assert_eq!(ev.speed, None);
    }

    #[test]
    fn claude_compact_boundary_record_sets_compaction_flag() {
        let record = serde_json::json!({
            "type": "system",
            "subtype": "compact_boundary",
            "timestamp": "2024-06-01T12:05:00Z",
            "content": "Compacted conversation"
        });

        let ev = parse_record(&record, RecordShape::Claude).expect("compact_boundary should parse");
        assert_eq!(ev.role, crate::analysis::model::Role::System);
        assert!(ev.is_compaction_boundary);
    }

    #[test]
    fn claude_compact_boundary_parses_manual_trigger_and_sizes() {
        let record = serde_json::json!({
            "type": "system",
            "subtype": "compact_boundary",
            "timestamp": "2024-06-01T12:05:00Z",
            "compactMetadata": {
                "trigger": "manual",
                "preTokens": 196_000,
                "postTokens": 11_000,
            }
        });

        let ev = parse_record(&record, RecordShape::Claude).expect("compact_boundary should parse");
        assert_eq!(
            ev.compaction_trigger,
            Some(crate::analysis::model::CompactionTrigger::Manual)
        );
        assert_eq!(ev.compaction_pre_tokens, Some(196_000));
        assert_eq!(ev.compaction_post_tokens, Some(11_000));
    }

    #[test]
    fn claude_compact_boundary_parses_auto_trigger() {
        let record = serde_json::json!({
            "type": "system",
            "subtype": "compact_boundary",
            "timestamp": "2024-06-01T12:05:00Z",
            "compactMetadata": {
                "trigger": "auto",
                "preTokens": 200_000,
                "postTokens": 12_000,
            }
        });

        let ev = parse_record(&record, RecordShape::Claude).expect("compact_boundary should parse");
        assert_eq!(
            ev.compaction_trigger,
            Some(crate::analysis::model::CompactionTrigger::Auto)
        );
    }

    #[test]
    fn claude_compact_boundary_without_metadata_leaves_trigger_and_sizes_none() {
        let record = serde_json::json!({
            "type": "system",
            "subtype": "compact_boundary",
            "timestamp": "2024-06-01T12:05:00Z",
        });

        let ev = parse_record(&record, RecordShape::Claude).expect("compact_boundary should parse");
        assert!(ev.is_compaction_boundary);
        assert_eq!(ev.compaction_trigger, None);
        assert_eq!(ev.compaction_pre_tokens, None);
        assert_eq!(ev.compaction_post_tokens, None);
    }

    #[test]
    fn claude_compact_boundary_without_post_tokens_leaves_it_none() {
        // Some older records omit postTokens entirely.
        let record = serde_json::json!({
            "type": "system",
            "subtype": "compact_boundary",
            "timestamp": "2024-06-01T12:05:00Z",
            "compactMetadata": {
                "trigger": "auto",
                "preTokens": 196_000,
            }
        });

        let ev = parse_record(&record, RecordShape::Claude).expect("compact_boundary should parse");
        assert_eq!(
            ev.compaction_trigger,
            Some(crate::analysis::model::CompactionTrigger::Auto)
        );
        assert_eq!(ev.compaction_pre_tokens, Some(196_000));
        assert_eq!(ev.compaction_post_tokens, None);
    }

    #[test]
    fn unrelated_system_records_do_not_set_compaction_flag() {
        // No subtype at all.
        let plain = serde_json::json!({
            "type": "system",
            "timestamp": "2024-06-01T12:05:00Z",
            "content": "hook ran"
        });
        let ev = parse_record(&plain, RecordShape::Claude).expect("system record should parse");
        assert!(!ev.is_compaction_boundary);

        // A different subtype.
        let other = serde_json::json!({
            "type": "system",
            "subtype": "turn_limit_reached",
            "content": "stop"
        });
        let ev = parse_record(&other, RecordShape::Claude).expect("system record should parse");
        assert!(!ev.is_compaction_boundary);
    }

    #[test]
    fn non_inert_claude_eventless_records_report_before_unusable() {
        let source = concat!(
            r#"{"type":"system","subtype":"away_summary","usage":{"input_tokens":1}}"#,
            "\n",
        );
        let mut sink = OrderedRecordSink::default();

        ClaudeSessionReader
            .visit_reader(
                BufReader::new(source.as_bytes()),
                &|| false,
                &mut sink,
                &HashSet::new(),
                ClaudeStreamState::default(),
            )
            .expect("read must succeed");

        assert_eq!(sink.records.len(), 3);
        assert!(matches!(
            &sink.records[1],
            NormalizedRecord::Observation(observation)
                if matches!(
                    observation.as_ref(),
                    EvidenceObservation::UnrecognizedType { discriminator, inert: false }
                        if discriminator == "system"
                )
        ));
        assert!(matches!(
            &sink.records[2],
            NormalizedRecord::Unusable(PartialReason::UnrecognizedRecordType)
        ));
    }

    /* ------------------------------------------------------------------
     * Fork sub-agent replay skip.
     * ------------------------------------------------------------------ */

    /// Writes `<home>/<project>/<session>/subagents/agent-<id>.jsonl` with
    /// `content` and returns its path. `home` stays alive for the caller.
    fn write_subagent_file(home: &Path, session: &str, id: &str, content: &str) -> PathBuf {
        let subs = home.join("project").join(session).join("subagents");
        std::fs::create_dir_all(&subs).expect("create subagents dir");
        let path = subs.join(format!("agent-{id}.jsonl"));
        std::fs::write(&path, content).expect("write subagent transcript");
        path
    }

    fn write_subagent_meta(path: &Path, meta_json: &str) {
        std::fs::write(path.with_extension("meta.json"), meta_json).expect("write meta.json");
    }

    #[test]
    fn fork_parent_path_uses_the_sibling_agent_when_parent_agent_id_is_present() {
        let path = PathBuf::from("/p/-Users-foo-bar/sess-1/subagents/agent-bbbb.jsonl");
        assert_eq!(
            fork_parent_path(&path, Some("aaaa")).unwrap(),
            PathBuf::from("/p/-Users-foo-bar/sess-1/subagents/agent-aaaa.jsonl"),
        );
    }

    #[test]
    fn fork_parent_path_falls_back_to_the_main_transcript_without_a_parent_agent_id() {
        let path = PathBuf::from("/p/-Users-foo-bar/sess-1/subagents/agent-bbbb.jsonl");
        assert_eq!(
            fork_parent_path(&path, None).unwrap(),
            PathBuf::from("/p/-Users-foo-bar/sess-1.jsonl"),
        );
    }

    #[test]
    fn read_fork_meta_is_none_when_the_sidecar_is_missing() {
        let home = TempDir::new().unwrap();
        let path = write_subagent_file(home.path(), "sess-1", "aaaa", "{}");
        assert!(read_fork_meta(&path).is_none());
    }

    #[test]
    fn read_fork_meta_is_none_for_malformed_json() {
        let home = TempDir::new().unwrap();
        let path = write_subagent_file(home.path(), "sess-1", "aaaa", "{}");
        write_subagent_meta(&path, "not json");
        assert!(read_fork_meta(&path).is_none());
    }

    #[test]
    fn read_fork_meta_parses_is_fork_and_parent_agent_id() {
        let home = TempDir::new().unwrap();
        let path = write_subagent_file(home.path(), "sess-1", "bbbb", "{}");
        write_subagent_meta(
            &path,
            r#"{"agentType":"fork","isFork":true,"parentAgentId":"aaaa","spawnDepth":2,"model":"inherit"}"#,
        );
        let meta = read_fork_meta(&path).expect("meta.json must parse");
        assert!(meta.is_fork);
        assert_eq!(meta.parent_agent_id.as_deref(), Some("aaaa"));
    }

    #[test]
    fn replay_skip_uuids_is_empty_when_the_sidecar_does_not_mark_a_fork() {
        let home = TempDir::new().unwrap();
        let path = write_subagent_file(home.path(), "sess-1", "aaaa", "{}");
        write_subagent_meta(
            &path,
            r#"{"agentType":"general-purpose","toolUseId":"toolu_x","spawnDepth":1,"model":"sonnet"}"#,
        );
        assert!(sidecar_fork_skip_uuids(&path).is_empty());
    }

    #[test]
    fn a_missing_fork_parent_that_appears_before_append_changes_prefix_ownership() {
        let dir = TempDir::new().unwrap();
        let inherited = FIRST_RECORD.replacen('{', r#"{"uuid":"inherited","#, 1);
        let path = write_source(&dir, inherited.as_bytes());
        let mut input = file_input(&path);
        input.fork_parent_session_id = Some("parent".into());
        let read = || {
            let mut sink = SessionCollector::new("claude", "claimed-session");
            let visit = ClaudeSessionReader
                .visit_claimed_resumed(
                    &input,
                    &claim_for_path(&path),
                    &fresh_snapshot(),
                    &|| false,
                    &mut sink,
                )
                .unwrap();
            assert_eq!(visit.outcome, VisitOutcome::AcceptedFull);
            assert!(visit.resume.is_none());
            sink.into_session().unwrap().events
        };
        let first = read();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].uuid.as_deref(), Some("inherited"));
        std::fs::write(dir.path().join("parent.jsonl"), &inherited).unwrap();
        std::fs::write(&path, format!("{inherited}{SECOND_RECORD}")).unwrap();
        let after = read();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].uuid, None);
    }

    #[test]
    fn a_new_fork_sidecar_rejects_an_existing_snapshot_before_delivery() {
        let dir = TempDir::new().unwrap();
        let path = write_subagent_file(dir.path(), "sess", "child", FIRST_RECORD);
        let input = file_input(&path);
        let mut first = SessionCollector::new("claude", "claimed-session");
        let visit = ClaudeSessionReader
            .visit_claimed_resumed(
                &input,
                &claim_for_path(&path),
                &fresh_snapshot(),
                &|| false,
                &mut first,
            )
            .unwrap();
        let snapshot = snapshot_from(visit.resume.unwrap());
        write_subagent_meta(
            &path,
            r#"{"agentType":"fork","isFork":true,"parentAgentId":"parent"}"#,
        );
        std::fs::write(&path, format!("{FIRST_RECORD}{SECOND_RECORD}")).unwrap();
        let mut sink = OrderedRecordSink::default();
        let visit = ClaudeSessionReader
            .visit_claimed_resumed(
                &input,
                &claim_for_path(&path),
                &snapshot,
                &|| false,
                &mut sink,
            )
            .unwrap();
        assert!(matches!(visit.outcome, VisitOutcome::SourceChanged(_)));
        assert!(visit.resume.is_none());
        assert!(sink.records.is_empty());
    }

    #[test]
    fn replay_skip_uuids_is_empty_when_the_parent_file_is_missing() {
        // `isFork` names a parent agent id with no matching file on disk —
        // read failure and unreadable meta.json fail open the same way, so
        // this stands in for both: nothing is skipped, today's duplicate
        // rows and degraded coverage stay exactly as they were.
        let home = TempDir::new().unwrap();
        let path = write_subagent_file(home.path(), "sess-1", "bbbb", "{}");
        write_subagent_meta(
            &path,
            r#"{"agentType":"fork","isFork":true,"parentAgentId":"missing-parent"}"#,
        );
        assert!(sidecar_fork_skip_uuids(&path).is_empty());
    }

    #[test]
    fn replay_skip_uuids_collects_the_direct_parents_uuids_with_a_parent_agent_id() {
        let home = TempDir::new().unwrap();
        write_subagent_file(
            home.path(),
            "sess-1",
            "aaaa",
            concat!(
                r#"{"type":"user","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"hi"}}"#,
                "\n",
                r#"{"type":"assistant","uuid":"u2","parentUuid":"u1","message":{"id":"m1","role":"assistant","content":[]}}"#,
                "\n",
            ),
        );
        let fork_path = write_subagent_file(
            home.path(),
            "sess-1",
            "bbbb",
            concat!(
                r#"{"type":"user","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"hi"}}"#,
                "\n",
                r#"{"type":"assistant","uuid":"u3","parentUuid":"u1","message":{"id":"m2","role":"assistant","content":[]}}"#,
                "\n",
            ),
        );
        write_subagent_meta(
            &fork_path,
            r#"{"agentType":"fork","isFork":true,"parentAgentId":"aaaa"}"#,
        );
        let skip = sidecar_fork_skip_uuids(&fork_path);
        assert_eq!(skip, HashSet::from(["u1".to_string(), "u2".to_string()]));
    }

    #[test]
    fn replay_skip_uuids_collects_the_main_transcripts_uuids_without_a_parent_agent_id() {
        let home = TempDir::new().unwrap();
        let project = home.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("sess-1.jsonl"),
            r#"{"type":"user","uuid":"root-1","parentUuid":null,"message":{"role":"user","content":"hi"}}"#,
        )
        .unwrap();
        let fork_path = write_subagent_file(
            home.path(),
            "sess-1",
            "bbbb",
            r#"{"type":"user","uuid":"root-1","parentUuid":null,"message":{"role":"user","content":"hi"}}"#,
        );
        write_subagent_meta(&fork_path, r#"{"agentType":"fork","isFork":true}"#);
        let skip = sidecar_fork_skip_uuids(&fork_path);
        assert_eq!(skip, HashSet::from(["root-1".to_string()]));
    }

    #[test]
    fn visit_reader_skips_records_whose_uuid_is_in_the_replay_set() {
        let source = concat!(
            r#"{"type":"assistant","uuid":"replayed-1","timestamp":"2024-06-01T12:00:00Z","message":{"id":"m1","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"text","text":"replayed"}]}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"new-1","timestamp":"2024-06-01T12:00:05Z","message":{"id":"m2","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":4,"output_tokens":2},"content":[{"type":"text","text":"new"}]}}"#,
            "\n",
        );
        let reader = BufReader::new(source.as_bytes());
        let mut collector = SessionCollector::new("claude", "fork-child");
        let replayed = HashSet::from(["replayed-1".to_string()]);
        let state = ClaudeSessionReader
            .visit_reader(
                reader,
                &|| false,
                &mut collector,
                &replayed,
                ClaudeStreamState::default(),
            )
            .expect("read must succeed");
        collector.finish(state.into_summary());
        let session = collector.into_session().expect("session must build");
        let uuids: Vec<Option<String>> = session
            .events
            .iter()
            .map(|event| event.uuid.clone())
            .collect();
        assert_eq!(uuids, vec![Some("new-1".to_string())]);
    }

    /* ------------------------------------------------------------------
     * In-file resume replay: a resumed session appends a replay of its
     * post-compaction segment to the same file, each record under its
     * original uuid. `ClaudeStreamState::seen_uuids` finds and skips it.
     * ------------------------------------------------------------------ */

    #[test]
    fn visit_reader_skips_an_in_file_replay_of_two_assistant_turns() {
        let source = concat!(
            r#"{"type":"assistant","uuid":"11111111-1111-4111-8111-000000000001","parentUuid":null,"timestamp":"2024-06-01T12:00:00Z","message":{"id":"m1","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"text","text":"first"}]}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"11111111-1111-4111-8111-000000000002","parentUuid":"11111111-1111-4111-8111-000000000001","timestamp":"2024-06-01T12:00:05Z","message":{"id":"m2","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":4,"output_tokens":2},"content":[{"type":"text","text":"second"}]}}"#,
            "\n",
            // Replay: same uuids, same timestamps, same message ids.
            r#"{"type":"assistant","uuid":"11111111-1111-4111-8111-000000000001","parentUuid":null,"timestamp":"2024-06-01T12:00:00Z","message":{"id":"m1","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"text","text":"first"}]}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"11111111-1111-4111-8111-000000000002","parentUuid":"11111111-1111-4111-8111-000000000001","timestamp":"2024-06-01T12:00:05Z","message":{"id":"m2","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":4,"output_tokens":2},"content":[{"type":"text","text":"second"}]}}"#,
            "\n",
        );
        let mut sink = RecordingSink::default();
        ClaudeSessionReader
            .visit_reader(
                BufReader::new(source.as_bytes()),
                &|| false,
                &mut sink,
                &HashSet::new(),
                ClaudeStreamState::default(),
            )
            .expect("read must succeed");
        assert_eq!(sink.events.len(), 2);
        assert_eq!(sink.turn_contents, 2);
        assert_eq!(sink.replayed_records, 2);
    }

    #[test]
    fn visit_reader_skips_a_replayed_compact_boundary() {
        let source = concat!(
            r#"{"type":"assistant","uuid":"22222222-2222-4222-8222-000000000001","parentUuid":null,"timestamp":"2024-06-01T12:00:00Z","message":{"id":"m1","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"text","text":"before"}]}}"#,
            "\n",
            r#"{"type":"system","subtype":"compact_boundary","uuid":"22222222-2222-4222-8222-000000000002","parentUuid":null,"logicalParentUuid":"22222222-2222-4222-8222-000000000001","timestamp":"2024-06-01T12:00:05Z","compactMetadata":{"trigger":"manual","preTokens":95000,"postTokens":15000}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"22222222-2222-4222-8222-000000000003","parentUuid":"22222222-2222-4222-8222-000000000002","timestamp":"2024-06-01T12:00:10Z","message":{"id":"m2","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":4,"output_tokens":2},"content":[{"type":"text","text":"after"}]}}"#,
            "\n",
            // Replay of the compaction boundary only, under the same uuid.
            r#"{"type":"system","subtype":"compact_boundary","uuid":"22222222-2222-4222-8222-000000000002","parentUuid":null,"logicalParentUuid":"22222222-2222-4222-8222-000000000001","timestamp":"2024-06-01T12:00:05Z","compactMetadata":{"trigger":"manual","preTokens":95000,"postTokens":15000}}"#,
            "\n",
        );
        let mut sink = RecordingSink::default();
        ClaudeSessionReader
            .visit_reader(
                BufReader::new(source.as_bytes()),
                &|| false,
                &mut sink,
                &HashSet::new(),
                ClaudeStreamState::default(),
            )
            .expect("read must succeed");
        let boundaries = sink
            .events
            .iter()
            .filter(|event| event.is_compaction_boundary)
            .count();
        assert_eq!(boundaries, 1);
        assert_eq!(sink.replayed_records, 1);
    }

    #[test]
    fn visit_reader_never_skips_a_repeated_unparseable_uuid() {
        let source = concat!(
            r#"{"type":"assistant","uuid":"not-a-uuid","parentUuid":null,"timestamp":"2024-06-01T12:00:00Z","message":{"id":"m1","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"text","text":"first"}]}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"not-a-uuid","parentUuid":null,"timestamp":"2024-06-01T12:00:05Z","message":{"id":"m2","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":4,"output_tokens":2},"content":[{"type":"text","text":"second"}]}}"#,
            "\n",
        );
        let mut sink = RecordingSink::default();
        ClaudeSessionReader
            .visit_reader(
                BufReader::new(source.as_bytes()),
                &|| false,
                &mut sink,
                &HashSet::new(),
                ClaudeStreamState::default(),
            )
            .expect("read must succeed");
        assert_eq!(sink.events.len(), 2);
        assert_eq!(sink.replayed_records, 0);
    }

    #[test]
    fn visit_reader_never_skips_a_record_with_no_uuid() {
        let source = concat!(
            r#"{"type":"assistant","timestamp":"2024-06-01T12:00:00Z","message":{"id":"m1","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"text","text":"first"}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2024-06-01T12:00:05Z","message":{"id":"m2","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":4,"output_tokens":2},"content":[{"type":"text","text":"second"}]}}"#,
            "\n",
        );
        let mut sink = RecordingSink::default();
        ClaudeSessionReader
            .visit_reader(
                BufReader::new(source.as_bytes()),
                &|| false,
                &mut sink,
                &HashSet::new(),
                ClaudeStreamState::default(),
            )
            .expect("read must succeed");
        assert_eq!(sink.events.len(), 2);
        assert_eq!(sink.replayed_records, 0);
    }

    /* ------------------------------------------------------------------
     * Phase 2: excluding a Claude fork's inherited records once the
     * shell has linked it to its parent session (fork_parent_session_id).
     * ------------------------------------------------------------------ */

    #[test]
    fn fork_parent_session_path_uses_the_sibling_top_level_transcript() {
        let path = PathBuf::from("/p/-Users-foo-bar/fork.jsonl");
        assert_eq!(
            fork_parent_session_path(&path, "parent").unwrap(),
            PathBuf::from("/p/-Users-foo-bar/parent.jsonl"),
        );
    }

    #[test]
    fn fork_parent_session_path_uses_the_sibling_subagent_transcript() {
        let path = PathBuf::from("/p/-Users-foo-bar/fork/subagents/agent-x.jsonl");
        assert_eq!(
            fork_parent_session_path(&path, "parent").unwrap(),
            PathBuf::from("/p/-Users-foo-bar/parent/subagents/agent-x.jsonl"),
        );
    }

    #[test]
    fn fork_parent_session_skip_uuids_is_empty_when_fork_parent_session_id_is_none() {
        let home = TempDir::new().unwrap();
        let path = write_subagent_file(home.path(), "fork", "x", "{}");
        assert!(fork_parent_session_skip_uuids(&path, None).is_empty());
    }

    #[test]
    fn fork_parent_session_skip_uuids_is_empty_when_the_parent_session_file_is_missing() {
        // A `fork_parent_session_id` naming a session with no matching
        // file on disk fails open, same as the sidecar mechanism: nothing
        // is skipped.
        let home = TempDir::new().unwrap();
        let path = write_subagent_file(home.path(), "fork", "x", "{}");
        assert!(fork_parent_session_skip_uuids(&path, Some("missing-parent")).is_empty());
    }

    #[test]
    fn fork_parent_session_skip_uuids_collects_the_top_level_parents_uuids() {
        let home = TempDir::new().unwrap();
        let project = home.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("parent.jsonl"),
            concat!(
                r#"{"type":"user","uuid":"p1","parentUuid":null,"message":{"role":"user","content":"hi"}}"#,
                "\n",
            ),
        )
        .unwrap();
        let fork_path = project.join("fork.jsonl");
        std::fs::write(&fork_path, "{}").unwrap();

        let skip = fork_parent_session_skip_uuids(&fork_path, Some("parent"));
        assert_eq!(skip, HashSet::from(["p1".to_string()]));
    }

    #[test]
    fn fork_parent_session_skip_uuids_collects_a_sibling_subagent_transcript() {
        let home = TempDir::new().unwrap();
        write_subagent_file(
            home.path(),
            "parent",
            "x",
            concat!(
                r#"{"type":"user","uuid":"s1","parentUuid":null,"message":{"role":"user","content":"hi"}}"#,
                "\n",
            ),
        );
        let fork_path = write_subagent_file(
            home.path(),
            "fork",
            "x",
            concat!(
                r#"{"type":"user","uuid":"s1","parentUuid":null,"message":{"role":"user","content":"hi"}}"#,
                "\n",
            ),
        );

        let skip = fork_parent_session_skip_uuids(&fork_path, Some("parent"));
        assert_eq!(skip, HashSet::from(["s1".to_string()]));
    }

    #[test]
    fn fork_parent_session_skip_uuids_defers_to_an_existing_sidecar_fork() {
        // `fork`'s sub-agent `bbbb` is already a sidecar fork of sibling
        // `aaaa`. A same-named session-wide parent also exists, but the
        // sidecar mechanism names the exact parent agent id and takes
        // priority: the session-wide lookup must not also run.
        let home = TempDir::new().unwrap();
        write_subagent_file(
            home.path(),
            "fork",
            "aaaa",
            concat!(
                r#"{"type":"user","uuid":"sidecar-1","parentUuid":null,"message":{"role":"user","content":"hi"}}"#,
                "\n",
            ),
        );
        let fork_path = write_subagent_file(home.path(), "fork", "bbbb", "{}");
        write_subagent_meta(
            &fork_path,
            r#"{"agentType":"fork","isFork":true,"parentAgentId":"aaaa"}"#,
        );
        write_subagent_file(
            home.path(),
            "parent-session",
            "bbbb",
            concat!(
                r#"{"type":"user","uuid":"session-wide-1","parentUuid":null,"message":{"role":"user","content":"hi"}}"#,
                "\n",
            ),
        );

        let skip = fork_parent_session_skip_uuids(&fork_path, Some("parent-session"));
        assert!(skip.is_empty());
    }

    #[test]
    fn a_subagent_forked_via_the_session_wide_parent_id_yields_no_events() {
        // `fork`'s sub-agent transcript is byte-identical to `parent`'s,
        // with no sidecar of its own: the shell's own fork lineage (not
        // the sidecar mechanism) is the only thing that can skip it.
        let home = TempDir::new().unwrap();
        write_subagent_file(
            home.path(),
            "parent",
            "x",
            concat!(
                r#"{"type":"user","uuid":"s1","parentUuid":null,"message":{"role":"user","content":"hi"}}"#,
                "\n",
            ),
        );
        let fork_path = write_subagent_file(
            home.path(),
            "fork",
            "x",
            concat!(
                r#"{"type":"user","uuid":"s1","parentUuid":null,"message":{"role":"user","content":"hi"}}"#,
                "\n",
            ),
        );
        let input = SessionInput {
            agent: "claude".to_string(),
            session_id: "agent-x".to_string(),
            source: RawSource::File(fork_path),
            fork_parent_session_id: Some("parent".to_string()),
            source_format: Default::default(),
        };
        let mut collector = SessionCollector::new("claude", "agent-x");

        ClaudeSessionReader
            .visit(&input, &mut collector)
            .expect("visit must succeed");

        let session = collector.into_session().expect("session must build");
        assert!(session.events.is_empty());
    }

    #[test]
    fn model_context_window_resolves_every_catalogued_and_tagged_id() {
        const ONE_MILLION_CATALOGUED: &[&str] = &[
            "claude-opus-5",
            "claude-mythos-5-1",
            "claude-fable-5",
            "claude-fable-5-1",
            "claude-sonnet-5",
            "claude-opus-4-6",
            "claude-opus-4-7-20260115",
            "claude-opus-4-8",
            "claude-sonnet-4-6",
        ];
        for id in ONE_MILLION_CATALOGUED {
            assert_eq!(
                model_context_window(id),
                Some((1_000_000, ContextWindowSource::Catalogued)),
                "id {id}"
            );
            let upper = id.to_ascii_uppercase();
            assert_eq!(
                model_context_window(&upper),
                Some((1_000_000, ContextWindowSource::Catalogued)),
                "upper-case id {upper}"
            );
        }

        const TWO_HUNDRED_K_CATALOGUED: &[&str] = &[
            "claude-opus-4-20250514",
            "claude-opus-4-1-20250805",
            "claude-sonnet-4-20250514",
            "claude-haiku-4-5-20251001",
            "claude-3-5-haiku-20241022",
        ];
        for id in TWO_HUNDRED_K_CATALOGUED {
            assert_eq!(
                model_context_window(id),
                Some((200_000, ContextWindowSource::Catalogued)),
                "id {id}"
            );
            let upper = id.to_ascii_uppercase();
            assert_eq!(
                model_context_window(&upper),
                Some((200_000, ContextWindowSource::Catalogued)),
                "upper-case id {upper}"
            );
        }

        assert_eq!(
            model_context_window("claude-sonnet-4-20250514[1m]"),
            Some((1_000_000, ContextWindowSource::Tagged))
        );
        assert_eq!(
            model_context_window("claude-fictional[1m]"),
            Some((1_000_000, ContextWindowSource::Tagged))
        );
        assert_eq!(
            model_context_window("claude-fictional[200k]"),
            Some((200_000, ContextWindowSource::Tagged))
        );
        assert_eq!(model_context_window("claude-fictional"), None);
        assert_eq!(model_context_window("claude-fictional[weird]"), None);
    }

    #[test]
    fn claude_stream_state_takes_the_larger_window_and_its_source() {
        let mut state = ClaudeStreamState::default();
        state.observe_model(Some("claude-haiku-4-5-20251001"));
        state.observe_model(Some("claude-opus-5"));
        let summary = state.into_summary();
        assert_eq!(summary.context_window, Some(1_000_000));
        assert_eq!(
            summary.context_window_source,
            ContextWindowSource::Catalogued
        );
    }

    #[test]
    fn claude_stream_state_infers_an_unrecognized_model() {
        let mut state = ClaudeStreamState::default();
        state.observe_model(Some("claude-fictional"));
        let summary = state.into_summary();
        assert_eq!(summary.context_window, None);
        assert_eq!(summary.context_window_source, ContextWindowSource::Inferred);
    }

    /// `"<synthetic>"` names no real model. When it is the only model the
    /// stream has observed so far, the mapped incident carries no model.
    #[test]
    fn api_error_observation_drops_a_synthetic_last_model() {
        let value = serde_json::json!({
            "type": "assistant",
            "isApiErrorMessage": true,
            "timestamp": "2026-01-05T10:00:06Z",
            "error": "server_error",
            "apiErrorStatus": 500,
        });
        let observation = api_error_observation(&value, Some("<synthetic>"))
            .expect("a 5xx status must map to a provider incident");
        let EvidenceObservation::ProviderIncident(incident) = observation else {
            panic!("expected a ProviderIncident observation");
        };
        assert_eq!(incident.model, None);
    }

    /// Pins the limit text shapes seen in real transcripts: a whole hour,
    /// a half hour, and a morning reset.
    #[test]
    fn quota_text_detail_reads_the_session_limit_and_its_reset_clock() {
        let cases = [
            (
                "You've hit your session limit · resets 2pm (Australia/Sydney)",
                14,
                0,
            ),
            (
                "You've hit your session limit · resets 2:30pm (Australia/Sydney)",
                14,
                30,
            ),
            (
                "You've hit your session limit · resets 9:15am (Australia/Sydney)",
                9,
                15,
            ),
            (
                "You've hit your session limit · resets 12am (Australia/Sydney)",
                0,
                0,
            ),
            (
                "You've hit your session limit · resets 12pm (Australia/Sydney)",
                12,
                0,
            ),
        ];
        for (text, hour, minute) in cases {
            let (limit_kind, clock) = quota_text_detail(text);
            assert_eq!(limit_kind, QuotaLimitKind::RollingWindow, "{text}");
            assert_eq!(
                clock,
                Some(QuotaResetClock {
                    hour,
                    minute,
                    zone: "Australia/Sydney".to_owned(),
                }),
                "{text}"
            );
        }
    }

    #[test]
    fn quota_text_detail_names_the_weekly_limit() {
        let (limit_kind, clock) =
            quota_text_detail("You've hit your weekly limit · resets 4pm (America/New_York)");
        assert_eq!(limit_kind, QuotaLimitKind::Weekly);
        assert_eq!(clock.expect("a reset clock").zone, "America/New_York");
    }

    /// An unreadable text still yields an incident. The status code proves
    /// the refusal, so only the family and the clock are lost.
    #[test]
    fn quota_text_detail_falls_back_when_the_text_does_not_match() {
        for text in [
            "API Error: 429 rate limit",
            "You've hit your session limit · resets soon",
            "You've hit your session limit · resets 25pm (Australia/Sydney)",
            "You've hit your session limit · resets 2pm (Australia Sydney)",
            // Text after the zone is a shape this parser does not know, so
            // the clock it reads is a guess.
            "You've hit your session limit · resets 2pm (Australia/Sydney) or later",
            "",
        ] {
            let (_, clock) = quota_text_detail(text);
            assert_eq!(clock, None, "{text}");
        }
        let (limit_kind, _) = quota_text_detail("API Error: 429 rate limit");
        assert_eq!(limit_kind, QuotaLimitKind::RateLimit);

        // Only whitespace follows the zone, so the text still matches.
        let (_, clock) =
            quota_text_detail("You've hit your session limit · resets 2pm (Australia/Sydney)  ");
        assert!(clock.is_some());
    }

    #[test]
    fn api_error_observation_maps_a_session_limit_to_a_quota_incident() {
        let value = serde_json::json!({
            "type": "assistant",
            "isApiErrorMessage": true,
            "timestamp": "2026-09-14T03:43:00Z",
            "error": "rate_limit",
            "apiErrorStatus": 429,
            "message": {
                "role": "assistant",
                "content": [{
                    "type": "text",
                    "text": "You've hit your session limit \u{b7} resets 2pm (Australia/Sydney)",
                }],
            },
        });
        let observation = api_error_observation(&value, Some("claude-sonnet-4-6"))
            .expect("a 429 status must map to a quota incident");
        let EvidenceObservation::QuotaIncident(incident) = observation else {
            panic!("expected a QuotaIncident observation");
        };
        assert_eq!(incident.limit_kind, QuotaLimitKind::RollingWindow);
        assert_eq!(incident.severity, QuotaHitSeverity::HardHit);
        assert_eq!(incident.reset_ts_ms, None);
        assert_eq!(
            incident.reset_clock,
            Some(QuotaResetClock {
                hour: 14,
                minute: 0,
                zone: "Australia/Sydney".to_owned(),
            })
        );
    }
}
