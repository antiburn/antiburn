//! Bounded scans of the owned event records in a pinned transcript.

use super::{ActivityEvidence, ActivityScan, event_fields, parse_timestamp};
use crate::discovery::ClaudeSource;
use crate::filesystem::FileGeneration;
use crate::header_file::{HeaderFileSource, parse_object};
use crate::opencode::check_deadline;
use crate::{CodexHeaderPolicy, Error, Limits, PROJECT_RECORD_BYTES, Result};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::time::Instant;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<Value>,
    id: Option<String>,
    uuid: Option<String>,
    session_id: Option<String>,
    agent_id: Option<String>,
    is_sidechain: Option<bool>,
    #[serde(borrow)]
    parent_session: Option<&'a RawValue>,
    role: Option<String>,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct MessageRole {
    role: String,
}

#[derive(Deserialize)]
struct CodexPayload<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    role: Option<String>,
    #[serde(borrow)]
    forked_from_id: Option<&'a RawValue>,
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

pub(super) fn claude(
    source: &ClaudeSource,
    limits: &Limits,
    deadline: Instant,
) -> Result<ActivityEvidence> {
    let mut scan = ActivityScan::new("claude");
    scan_file(
        || source.directory.source_file(&source.filename),
        limits,
        deadline,
        |_, raw| {
            let record = record(raw)?;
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

pub(super) fn codex(
    source: &HeaderFileSource,
    policy: Option<CodexHeaderPolicy>,
    limits: &Limits,
    deadline: Instant,
) -> Result<ActivityEvidence> {
    let mut scan = ActivityScan::new("codex");
    let mut fork = false;
    scan_file(
        || source.pin(limits).map(|(file, _)| file),
        limits,
        deadline,
        |first, raw| {
            if first {
                let mut header = raw;
                crate::codex::read_header(&mut header, &source.native_session_id, policy)?;
            }
            let record = record(raw)?;
            let time = timestamp(record.timestamp.as_ref());
            if first {
                let payload: CodexPayload<'_> =
                    parse_object(record.payload.ok_or(Error::InvalidSource)?.get())
                        .ok_or(Error::InvalidSource)?;
                fork = payload.forked_from_id.is_some();
                return Ok(());
            }
            // Codex can replay parent items without a per-record thread ID.
            if fork || record.kind.as_deref() != Some("response_item") {
                return Ok(());
            }
            let raw_payload = record.payload.ok_or(Error::InvalidSource)?;
            let payload: CodexPayload<'_> =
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
                time,
                &[kind.as_bytes(), &payload_bytes(raw_payload, fields)?],
            );
            Ok(())
        },
    )?;
    Ok(scan.finish(None))
}

pub(super) fn pi(
    source: &HeaderFileSource,
    limits: &Limits,
    deadline: Instant,
) -> Result<ActivityEvidence> {
    let mut scan = ActivityScan::new("pi");
    let mut fork = false;
    scan_file(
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
                fork = record.parent_session.is_some();
                return Ok(());
            }
            // Pi can copy branch entries with their original IDs and dates.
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
