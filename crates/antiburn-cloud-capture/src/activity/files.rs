//! Bounded scans of the owned event records in a pinned transcript.

use super::{ActivityEvidence, ActivityScan, event_fields, parse_timestamp};
use crate::discovery::ClaudeSource;
use crate::filesystem::FileGeneration;
use crate::header_file::{HeaderFileSource, parse_object};
use crate::metadata::unique_json_fields;
use crate::opencode::check_deadline;
use crate::{CodexHeaderPolicy, Error, Limits, PROJECT_RECORD_BYTES, Result};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::time::Instant;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<Value>,
    ordinal: Option<Value>,
    id: Option<String>,
    uuid: Option<String>,
    session_id: Option<String>,
    agent_id: Option<String>,
    is_sidechain: Option<bool>,
    #[serde(default, deserialize_with = "has_fork_field")]
    forked_from: bool,
    #[serde(borrow)]
    parent_session: Option<&'a RawValue>,
    role: Option<String>,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
    #[serde(borrow)]
    metadata: Option<&'a RawValue>,
}

// A null forkedFrom is conflicting evidence. Pass it to the metadata scanner.
fn has_fork_field<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| true)
}

impl Record<'_> {
    fn ordinal(&self) -> Option<u64> {
        self.ordinal.as_ref()?.as_u64()
    }
}

#[derive(Deserialize)]
struct MessageRole {
    role: String,
}

#[derive(Deserialize)]
struct CodexPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    role: Option<String>,
}

#[derive(Deserialize)]
struct CodexActivityHeader<'a> {
    #[serde(borrow)]
    forked_from_id: Option<&'a RawValue>,
    #[serde(default)]
    attached_thread: bool,
    thread_source: Option<String>,
    history_mode: Option<String>,
    #[serde(borrow)]
    history_base: Option<&'a RawValue>,
    // An explicit null leaves the copied history boundary unproved.
    #[serde(default, deserialize_with = "present_start_ordinal")]
    subagent_history_start_ordinal: Option<Option<u64>>,
}

fn present_start_ordinal<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Option<u64>>, D::Error> {
    Option::<u64>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct CodexEventMetadata {
    inherited_user_message: Option<Value>,
}

enum CodexActivityScope {
    Owned,
    Unproved,
    SpawnTail { start: u64, next: u64 },
    SideChat(SideChatBootstrap),
}

impl CodexActivityScope {
    fn from_header(record: &Record<'_>, spawned: bool, id: &str) -> Result<Self> {
        let raw = record.payload.ok_or(Error::InvalidSource)?;
        let header =
            parse_object::<CodexActivityHeader<'_>>(raw.get()).ok_or(Error::InvalidSource)?;
        let fork = header.forked_from_id.is_some();
        let valid_fork = header
            .forked_from_id
            .and_then(|value| serde_json::from_str::<String>(value.get()).ok())
            .is_some_and(|parent| parent != id && crate::contract::safe_id(&parent));
        if header.attached_thread || header.thread_source.as_deref() == Some("tui_side_chat") {
            let attached = header.attached_thread
                && header.thread_source.as_deref() == Some("tui_side_chat")
                && valid_fork;
            return Ok(if attached {
                Self::SideChat(SideChatBootstrap::OwnedSettings)
            } else {
                Self::Unproved
            });
        }
        if spawned
            && header.thread_source.as_deref() == Some("subagent")
            && header.history_mode.as_deref() == Some("paginated")
            && header.history_base.is_none()
            && (!fork || valid_fork)
            && record.ordinal() == Some(0)
            && let Some(Some(start)) = header.subagent_history_start_ordinal
            && start > 0
        {
            return Ok(Self::SpawnTail { start, next: 1 });
        }
        Ok(
            if fork
                || header.history_base.is_some()
                || header.subagent_history_start_ordinal.is_some()
            {
                Self::Unproved
            } else {
                Self::Owned
            },
        )
    }

    /// Check every saved ordinal, including the copied records before the boundary.
    /// Once the sequence breaks, later records cannot prove ownership.
    fn includes(&mut self, record: &Record<'_>, thread: &str) -> bool {
        match self {
            Self::Owned => true,
            Self::Unproved => false,
            Self::SpawnTail { start, next } => {
                let owned = *next >= *start;
                let kind = record.kind.as_deref();
                if record.ordinal() != Some(*next)
                    || matches!(
                        kind,
                        None | Some("" | "history_base" | "invalid_or_unfinished_json")
                    )
                    || (owned && kind == Some("session_meta"))
                {
                    *self = Self::Unproved;
                    return false;
                }
                *next += 1;
                owned
            }
            Self::SideChat(bootstrap) => {
                if bootstrap.ends_at(record, thread, [SIDE_CHAT_POLICY, SIDE_CHAT_BOUNDARY]) {
                    *self = Self::Owned;
                }
                false
            }
        }
    }
}

// Codex c376cf7396eff83ce4c6ac61b9553df142e7a0be writes these two complete
// messages in this order before its first side-chat turn.
const SIDE_CHAT_POLICY: &str = "85f60c1cbaaa657cdb2fd17ef1356e3fa90405e87e71d3f9679743b05ad348c8";
const SIDE_CHAT_BOUNDARY: &str = "fa04c84686daa9d52d0f6703dab85bf3db3a3c4976f2fb70d84a8713e779b1d7";

enum SideChatBootstrap {
    OwnedSettings,
    Policy,
    Boundary,
    Unproved,
}

impl SideChatBootstrap {
    /// Codex writes the child's settings after the copied prefix. Only the
    /// exact bootstrap immediately after those settings proves the owned tail.
    fn ends_at(&mut self, record: &Record<'_>, thread: &str, digests: [&str; 2]) -> bool {
        if matches!(self, Self::Unproved) {
            return false;
        }
        let Some(payload) = record.payload.and_then(unique_json_fields) else {
            if !matches!(self, Self::OwnedSettings) {
                *self = Self::Unproved;
            }
            return false;
        };
        let field = |key| {
            payload
                .get(key)
                .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
        };
        let kind = field("type");
        if record.kind.as_deref() == Some("event_msg")
            && field("thread_id").as_deref() == Some(thread)
        {
            if kind.as_deref() == Some("thread_settings_applied")
                && matches!(self, Self::OwnedSettings | Self::Policy)
                && payload
                    .get("thread_settings")
                    .is_some_and(|raw| raw.get().trim_start().starts_with('{'))
            {
                // Codex can save the same settings again with the injected batch.
                *self = Self::Policy;
                return false;
            }
            if matches!(kind.as_deref(), Some("task_started" | "turn_started")) {
                *self = Self::Unproved;
            }
        }
        if matches!(self, Self::OwnedSettings | Self::Unproved) {
            return false;
        }
        let digest = if record.kind.as_deref() == Some("response_item")
            && kind.as_deref() == Some("message")
        {
            payload
                .get("content")
                .and_then(|raw| serde_json::from_str::<[&RawValue; 1]>(raw.get()).ok())
                .and_then(|[part]| unique_json_fields(part))
                .and_then(|part| {
                    if serde_json::from_str::<String>(part.get("type")?.get())
                        .ok()?
                        .as_str()
                        != "input_text"
                    {
                        return None;
                    }
                    serde_json::from_str::<String>(part.get("text")?.get()).ok()
                })
                .map(|text| crate::contract::hex(&Sha256::digest(text.as_bytes())))
        } else {
            None
        };
        match (&self, field("role").as_deref(), digest.as_deref()) {
            (Self::Policy, Some("developer"), Some(digest)) if digest == digests[0] => {
                *self = Self::Boundary;
            }
            (Self::Boundary, Some("user"), Some(digest)) if digest == digests[1] => {
                return true;
            }
            _ => *self = Self::Unproved,
        }
        false
    }
}

/// Read only the supported event fields. Reject duplicate evidence fields.
fn record(raw: &[u8]) -> Result<Record<'_>> {
    let json = std::str::from_utf8(raw).map_err(|_| Error::InvalidSource)?;
    parse_object(json).ok_or(Error::InvalidSource)
}

fn timestamp(value: Option<&Value>) -> Option<i64> {
    parse_timestamp(value?.as_str()?)
}

/// Ignore JSON whitespace and object key order in the selected event fields.
fn payload_bytes(payload: &RawValue, fields: &[&str]) -> Result<Vec<u8>> {
    let payload: Value = serde_json::from_str(payload.get()).map_err(|_| Error::InvalidSource)?;
    event_fields(&payload, fields)
}

pub(crate) fn claude(
    source: &ClaudeSource,
    limits: &Limits,
    deadline: Instant,
    mut forks: Option<&mut crate::stream::NativeMetadata>,
) -> Result<ActivityEvidence> {
    let mut scan = ActivityScan::new("claude");
    scan_file(
        || source.directory.source_file(&source.filename),
        limits,
        deadline,
        |_, raw| {
            let record = record(raw)?;
            if record.forked_from
                && let Some(scanner) = &mut forks
            {
                scanner.feed(raw);
            }
            let role = record.kind.as_deref().unwrap_or_default();
            if !matches!(role, "user" | "assistant")
                || record.session_id.as_deref() != Some(source.native_session_id.as_str())
                || record.agent_id != source.native_agent_id
                || (source.native_agent_id.is_none() && record.is_sidechain == Some(true))
            {
                return Ok(());
            }
            let message = record.message.ok_or(Error::InvalidSource)?;
            let id = record.uuid.as_deref().ok_or(Error::InvalidSource)?;
            let payload = payload_bytes(message, &["content"])?;
            scan.event(
                timestamp(record.timestamp.as_ref()),
                &[role.as_bytes(), id.as_bytes(), &payload],
            );
            Ok(())
        },
    )?;
    Ok(scan.finish(None))
}

pub(crate) fn codex(
    source: &HeaderFileSource,
    policy: Option<CodexHeaderPolicy>,
    limits: &Limits,
    deadline: Instant,
    mut observe_header: impl FnMut(crate::codex::CodexHeader),
) -> Result<ActivityEvidence> {
    let mut scan = ActivityScan::new("codex");
    let mut scope = CodexActivityScope::Unproved;
    scan_file(
        || source.pin(limits).map(|(file, _)| file),
        limits,
        deadline,
        |first, raw| {
            let record = record(raw)?;
            if first {
                let mut header = raw;
                let header = crate::codex::read_header(
                    &mut header,
                    &source.native_session_id,
                    policy.map(|policy| (source.path.as_path(), policy)),
                )?;
                scope = CodexActivityScope::from_header(
                    &record,
                    header.is_spawn(&source.native_session_id),
                    &source.native_session_id,
                )?;
                observe_header(header);
                return Ok(());
            }
            if !scope.includes(&record, &source.native_session_id)
                || record.kind.as_deref() != Some("response_item")
            {
                return Ok(());
            }
            if let Some(metadata) = record.metadata
                && parse_object::<CodexEventMetadata>(metadata.get())
                    .ok_or(Error::InvalidSource)?
                    .inherited_user_message
                    .is_some_and(|flag| flag != false)
            {
                return Ok(());
            }
            let raw_payload = record.payload.ok_or(Error::InvalidSource)?;
            let payload: CodexPayload =
                parse_object(raw_payload.get()).ok_or(Error::InvalidSource)?;
            let kind = payload.kind.as_deref().unwrap_or_default();
            let fields: &[&str] = match kind {
                "message" if matches!(payload.role.as_deref(), Some("user" | "assistant")) => {
                    &["id", "role", "content"]
                }
                "function_call" | "custom_tool_call" => {
                    &["id", "call_id", "name", "arguments", "input"]
                }
                "function_call_output" | "custom_tool_call_output" => &["id", "call_id", "output"],
                "web_search_call" => &["id", "action", "status"],
                _ => return Ok(()),
            };
            scan.event(
                timestamp(record.timestamp.as_ref()),
                &[kind.as_bytes(), &payload_bytes(raw_payload, fields)?],
            );
            Ok(())
        },
    )?;
    Ok(scan.finish(None))
}

#[cfg(test)]
#[test]
fn side_chat_ignores_copied_bootstrap_and_starts_before_the_owned_settings() {
    use serde_json::json;

    let event = |kind, thread| {
        json!({"type": "event_msg", "payload": {
            "type": kind, "thread_id": thread, "thread_settings": {"model": "invented"}
        }})
    };
    let message = |role, text| {
        json!({"type": "response_item", "payload": {
            "type": "message", "role": role, "content": [{"type": "input_text", "text": text}]
        }})
    };
    let digest = |text: &str| crate::contract::hex(&Sha256::digest(text.as_bytes()));
    let digests = [digest("invented policy"), digest("invented boundary")];
    let policy = message("developer", "invented policy");
    let boundary = message("user", "invented boundary");
    let owned = event("thread_settings_applied", "side");
    let mut bootstrap = SideChatBootstrap::OwnedSettings;
    let advance = |bootstrap: &mut SideChatBootstrap, frame: &Value| {
        let raw = frame.to_string();
        bootstrap.ends_at(
            &record(raw.as_bytes()).unwrap(),
            "side",
            [&digests[0], &digests[1]],
        )
    };
    for copied in [
        event("thread_settings_applied", "parent"),
        json!({"type": "turn_context", "payload": {"thread_id": "side"}}),
        policy.clone(),
        boundary.clone(),
        event("task_started", "parent"),
        json!({"type": "event_msg", "payload": {"type": "turn_started", "turn_id": "copied"}}),
    ] {
        assert!(!advance(&mut bootstrap, &copied));
    }
    for frame in [&owned, &owned, &policy] {
        assert!(!advance(&mut bootstrap, frame));
    }
    assert!(advance(&mut bootstrap, &boundary));

    let mut bootstrap = SideChatBootstrap::OwnedSettings;
    for frame in [&event("turn_started", "side"), &owned, &policy, &boundary] {
        assert!(!advance(&mut bootstrap, frame));
    }
}

pub(super) fn pi(
    source: &HeaderFileSource,
    limits: &Limits,
    deadline: Instant,
) -> Result<ActivityEvidence> {
    let mut scan = ActivityScan::new("pi");
    let mut fork = false;
    let mut inherited = source.pi_child.as_ref().map_or(0, |proof| proof.inherited);
    let generation = scan_file(
        || source.pin(limits).map(|(file, _)| file),
        limits,
        deadline,
        |first, raw| {
            let record = record(raw)?;
            let time = timestamp(record.timestamp.as_ref());
            if first {
                if raw.len() > 64 * 1024
                    || record.kind.as_deref() != Some("session")
                    || record.id.as_deref() != Some(source.native_session_id.as_str())
                {
                    return Err(Error::InvalidSource);
                }
                fork = record.parent_session.is_some() && source.pi_child.is_none();
                return Ok(());
            }
            // Pi can copy branch entries with their original IDs and dates.
            if inherited > 0 {
                inherited -= 1;
                return Ok(());
            }
            if fork || record.kind.as_deref() != Some("message") {
                return Ok(());
            }
            let id = record.id.as_deref().ok_or(Error::InvalidSource)?;
            let message = record.message.ok_or(Error::InvalidSource)?;
            let data: MessageRole = parse_object(message.get()).ok_or(Error::InvalidSource)?;
            if matches!(data.role.as_str(), "user" | "assistant" | "toolResult") {
                let payload = payload_bytes(
                    message,
                    &["role", "content", "toolCallId", "toolName", "isError"],
                )?;
                scan.event(time, &[id.as_bytes(), &payload]);
            }
            Ok(())
        },
    )?;
    if let Some(proof) = &source.pi_child {
        proof.verify(source, &generation)?;
    }
    Ok(scan.finish(None))
}

/// Inspect Cursor CLI role/message records. Idle status and sidecar metadata
/// do not enter the fingerprint.
pub(crate) fn inspect_cursor_cli(scan: &mut ActivityScan, first: bool, raw: &[u8]) -> Result<()> {
    let record = record(raw)?;
    let role = record.role.as_deref().unwrap_or_default();
    if first {
        #[derive(Deserialize)]
        struct FirstMessage<'a> {
            #[serde(borrow)]
            content: &'a RawValue,
        }
        let message: FirstMessage<'_> =
            parse_object(record.message.ok_or(Error::InvalidSource)?.get())
                .ok_or(Error::InvalidSource)?;
        if role != "user" || !message.content.get().starts_with('[') {
            return Err(Error::InvalidSource);
        }
    }
    if matches!(role, "user" | "assistant") {
        let message = record.message.ok_or(Error::InvalidSource)?;
        scan.event(
            None,
            &[role.as_bytes(), &payload_bytes(message, &["content"])?],
        );
    }
    Ok(())
}

/// Read complete records from one regular, single-link file. Reopen through the
/// admitted directory to reject replacement at the source entry. Return the
/// generation that was read so callers can bind their proof to that version.
pub(crate) fn scan_file(
    open: impl Fn() -> Result<File>,
    limits: &Limits,
    deadline: Instant,
    mut inspect: impl FnMut(bool, &[u8]) -> Result<()>,
) -> Result<FileGeneration> {
    let mut file = open()?;
    #[cfg(windows)]
    let _read_pin = crate::windows::pin_source_read(&file)?;
    let before = FileGeneration::read(&file)?;
    if before.len() > limits.source_bytes {
        return Err(Error::Limit);
    }
    let mut reader = BufReader::with_capacity(64 * 1024, (&mut file).take(before.len()));
    let mut record = Vec::new();
    let mut first = true;
    let mut remaining = before.len();
    while remaining > 0 {
        check_deadline(deadline)?;
        record.clear();
        let len = (&mut reader)
            .take(PROJECT_RECORD_BYTES as u64 + 1)
            .read_until(b'\n', &mut record)?;
        if len > PROJECT_RECORD_BYTES {
            return Err(Error::Limit);
        }
        if record.last() != Some(&b'\n') {
            break;
        }
        inspect(first, &record)?;
        first = false;
        remaining -= len as u64;
    }
    if !before.matches(&file)? || !before.matches(&open()?)? {
        return Err(Error::SourceChanged);
    }
    if remaining > 0 {
        return Err(Error::InvalidSource);
    }
    check_deadline(deadline)?;
    Ok(before)
}

#[cfg(test)]
mod tests {
    use super::scan_file;
    use crate::{Error, Limits};
    use std::fs::{self, File, OpenOptions};
    #[cfg(unix)]
    use std::io::Write;
    use std::time::{Duration, Instant};

    #[test]
    fn rejects_source_replacement_after_reading_a_record() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("activity.jsonl");
        let next = directory.path().join("replacement.jsonl");
        let previous = directory.path().join("previous.jsonl");
        fs::write(&path, b"{}\n").unwrap();
        fs::write(&next, b"{}\n").unwrap();
        let result = scan_file(
            || Ok(File::open(&path)?),
            &Limits::default(),
            Instant::now() + Duration::from_secs(1),
            |_, _| {
                fs::rename(&path, &previous)?;
                Ok(fs::rename(&next, &path)?)
            },
        );
        assert!(matches!(result, Err(Error::SourceChanged)));
    }

    #[cfg(unix)]
    #[test]
    fn reports_a_partial_record_as_changed_if_the_file_grows_during_the_scan() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("activity.jsonl");
        fs::write(&path, b"{}\n{").unwrap();
        let result = scan_file(
            || Ok(File::open(&path)?),
            &Limits::default(),
            Instant::now() + Duration::from_secs(1),
            |_, _| {
                Ok(OpenOptions::new()
                    .append(true)
                    .open(&path)?
                    .write_all(b"}\n")?)
            },
        );
        assert!(matches!(result, Err(Error::SourceChanged)));
    }

    #[cfg(windows)]
    #[test]
    fn defers_a_scan_with_an_open_writer_and_denies_write_opens_during_a_read() {
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("activity.jsonl");
        fs::write(&path, b"{}\n").unwrap();
        let writer = OpenOptions::new().write(true).open(&path).unwrap();
        let result = scan_file(
            || Ok(File::open(&path)?),
            &Limits::default(),
            Instant::now() + Duration::from_secs(5),
            |_, _| panic!("a busy file must not be read"),
        );
        assert!(matches!(result, Err(Error::Busy)));
        drop(writer);

        let mut scanned = false;
        scan_file(
            || Ok(File::open(&path)?),
            &Limits::default(),
            Instant::now() + Duration::from_secs(5),
            |_, _| {
                let error = OpenOptions::new().write(true).open(&path).unwrap_err();
                assert_eq!(error.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
                scanned = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(scanned);
        assert!(OpenOptions::new().write(true).open(&path).is_ok());
    }
}
