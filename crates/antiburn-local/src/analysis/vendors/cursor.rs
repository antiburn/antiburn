//! Cursor adapter for CLI transcripts and synthesized IDE/store sessions.

use std::io::{BufReader, Read};

use anyhow::Context;
use serde_json::Value;
use time::{Date, Month, PrimitiveDateTime, Time, UtcOffset};

use crate::analysis::framing::{BoundedJsonlReader, FramedRecord, RecordSkip};
use crate::analysis::interface::{
    ContentAuthority, ContentKind, ContentPart, NormalizedRecord, RawSource, RecordSink,
    SessionCollector, SessionInput, SessionReader, SessionSummary, TurnContent, VisitOutcome,
};
use crate::analysis::model::{NormalizedSession, Role, ToolCall};
use crate::analysis::records::{RecordShape, parse_record, parse_ts};
use crate::analysis::source_validity::{AppendOnlyGuarantee, PinnedSource, SourceClaim};

mod desktop;

pub struct CursorSessionReader;

impl SessionReader for CursorSessionReader {
    fn agent(&self) -> &'static str {
        "cursor"
    }

    fn capabilities(&self, input: &SessionInput) -> crate::analysis::SourceCapabilities {
        cursor_capabilities(input)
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
        let summary = match &input.source {
            RawSource::File(path) => visit_cursor_reader(
                BufReader::new(std::fs::File::open(path)?),
                input,
                &|| false,
                sink,
            )?,
            RawSource::Jsonl(content) => {
                let suffix: &[u8] = if content.ends_with('\n') { b"" } else { b"\n" };
                visit_cursor_reader(
                    BufReader::new(content.as_bytes().chain(suffix)),
                    input,
                    &|| false,
                    sink,
                )?
            }
            RawSource::Sqlite(_) => {
                anyhow::bail!("Cursor SQLite input requires a synthesized transcript")
            }
            RawSource::ClineBundle { .. } => anyhow::bail!("Cline bundle is not a Cursor source"),
            RawSource::KiroCliV2Bundle { .. } => {
                anyhow::bail!("Kiro bundle is not a Cursor source")
            }
            RawSource::KiroCliV3Bundle { .. } => {
                anyhow::bail!("Kiro bundle is not a Cursor source")
            }
            RawSource::CopilotCliBundle { .. } => {
                anyhow::bail!("Copilot bundle is not a Cursor source")
            }
        };
        sink.finish(summary);
        Ok(VisitOutcome::Unvalidated)
    }

    fn visit_claimed(
        &self,
        input: &SessionInput,
        claim: &SourceClaim,
        guarantee: AppendOnlyGuarantee,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<VisitOutcome> {
        let RawSource::File(path) = &input.source else {
            anyhow::bail!("a claimed Cursor source must be a file");
        };
        let mut pinned = match PinnedSource::open(path, claim.clone())? {
            Ok(pinned) => pinned,
            Err(reason) => return Ok(VisitOutcome::SourceChanged(reason)),
        };
        let limit = match guarantee {
            AppendOnlyGuarantee::Evidenced => claim.boundary,
            AppendOnlyGuarantee::Absent => u64::MAX,
        };
        let summary =
            visit_cursor_reader(BufReader::new(pinned.reader(limit)), input, cancel, sink)?;
        let outcome = match guarantee {
            AppendOnlyGuarantee::Evidenced => pinned.recheck_prefix()?.map_or(
                VisitOutcome::AcceptedPrefix {
                    boundary: claim.boundary,
                },
                VisitOutcome::SourceChanged,
            ),
            AppendOnlyGuarantee::Absent => pinned
                .recheck_full()?
                .map_or(VisitOutcome::AcceptedFull, VisitOutcome::SourceChanged),
        };
        if !matches!(outcome, VisitOutcome::SourceChanged(_)) {
            sink.finish(summary);
        }
        Ok(outcome)
    }
}

fn cursor_capabilities(input: &SessionInput) -> crate::analysis::SourceCapabilities {
    use crate::analysis::{SourceCapabilities, SourceFormat};

    let format = input.source_format_or(SourceFormat::CursorJsonl);
    if matches!(format, SourceFormat::CursorLegacyChatJson) {
        SourceCapabilities::uncharacterized(format)
    } else {
        SourceCapabilities {
            source_format: format,
            ..SourceCapabilities::cursor()
        }
    }
}

fn visit_cursor_reader(
    reader: impl std::io::BufRead,
    input: &SessionInput,
    cancel: &dyn Fn() -> bool,
    sink: &mut dyn RecordSink,
) -> anyhow::Result<SessionSummary> {
    let mut reader = BoundedJsonlReader::new(reader);
    let mut desktop = desktop::DesktopEvidence::new(input);
    let mut session_model = None;
    let mut header_model = None;
    let mut attribution_incomplete = false;
    while let Some(record) = reader.next_record(cancel) {
        match record {
            FramedRecord::Complete { bytes, index } => {
                let record = std::str::from_utf8(bytes).context("Cursor record is not UTF-8")?;
                let Ok(value) = serde_json::from_str::<Value>(record) else {
                    if input.source_format == crate::analysis::SourceFormat::CursorIdeComposer {
                        sink.tool_result_gap();
                    }
                    sink.record(NormalizedRecord::Unusable(
                        crate::analysis::PartialReason::MalformedRecord,
                    ));
                    continue;
                };
                if session_model.is_none() {
                    session_model = model_from(&value).map(str::to_owned);
                }
                if is_cursor_metadata(&value) {
                    desktop.metadata(&value, index, sink);
                    header_model = model_from(&value).map(str::to_owned);
                    if value.get("cursor_scope_ordering").and_then(Value::as_str)
                        == Some("unproven")
                    {
                        sink.record(NormalizedRecord::Unusable(
                            crate::analysis::PartialReason::AttributionIncomplete,
                        ));
                    }
                    continue;
                }
                desktop.observe(&value, index, sink);
                let Some(mut event) = parse_record(&value, RecordShape::Cursor) else {
                    if input.source_format == crate::analysis::SourceFormat::CursorIdeComposer {
                        sink.tool_result_gap();
                    }
                    sink.record(NormalizedRecord::Unusable(
                        crate::analysis::PartialReason::UnrecognizedRecordType,
                    ));
                    continue;
                };
                if event.ts_ms.is_none() {
                    event.ts_ms = embedded_timestamp(&value);
                }
                event.model = model_from(&value)
                    .map(str::to_owned)
                    .or_else(|| header_model.clone());
                add_cursor_tool_calls(&value, &mut event);
                if is_cursor_tool_result_only(&value) {
                    event.role = Role::Tool;
                }
                if event.role == Role::Assistant {
                    event.missing_usage = [true; 4];
                }
                attribution_incomplete |= event.ts_ms.is_none()
                    || (event.role == Role::Assistant && event.model.is_none());
                if event.uuid.is_none() {
                    event.uuid = cursor_record_id(&value).map(str::to_owned);
                }
                let mut content = cursor_content_parts(&value, event.role);
                add_cursor_rich_result(&value, event.role, &mut content);
                sink.record(NormalizedRecord::MetricsEvent(Box::new(event)));
                if !content.is_empty() {
                    sink.record(NormalizedRecord::TurnContent(Box::new(TurnContent {
                        parts: content,
                    })));
                }
            }
            FramedRecord::Skipped(RecordSkip::ReadFailed { index, kind }) => {
                anyhow::bail!("Cursor record {index} read failed: {kind:?}");
            }
            FramedRecord::Skipped(RecordSkip::Cancelled { index }) => {
                anyhow::bail!("Cursor record {index} read was cancelled");
            }
            FramedRecord::Skipped(skip) => {
                if input.source_format == crate::analysis::SourceFormat::CursorIdeComposer {
                    sink.tool_result_gap();
                }
                sink.record(NormalizedRecord::Unusable(skip.partial_reason()));
            }
        }
    }
    desktop.finish(sink);
    Ok(SessionSummary {
        model: session_model,
        coverage_gaps: attribution_incomplete
            .then_some(crate::analysis::PartialReason::AttributionIncomplete)
            .into_iter()
            .collect(),
        ..SessionSummary::default()
    })
}

fn is_cursor_metadata(value: &Value) -> bool {
    value.get("cursor_source").and_then(Value::as_str).is_some()
}

fn cursor_record_id(value: &Value) -> Option<&str> {
    ["bubbleId", "messageId", "id"]
        .into_iter()
        .find_map(|key| value.get(key).and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty())
}

fn model_from(value: &Value) -> Option<&str> {
    value
        .pointer("/message/model")
        .or_else(|| value.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty() && !model.eq_ignore_ascii_case("default"))
}

fn cursor_content(value: &Value) -> Option<&Value> {
    value
        .pointer("/message/content")
        .or_else(|| value.get("content"))
}

fn add_cursor_tool_calls(value: &Value, event: &mut crate::analysis::model::NormalizedEvent) {
    let Some(Value::Array(blocks)) = cursor_content(value) else {
        return;
    };
    let mut parsed_names = event
        .tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect::<Vec<_>>();
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        if !is_cursor_tool_call_kind(kind) {
            continue;
        }
        let name = block
            .get("name")
            .or_else(|| block.get("toolName"))
            .or_else(|| block.get("tool"))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty());
        let input = cursor_tool_input(block);
        if let Some(name) = name {
            if let Some(index) = parsed_names.iter().position(|parsed| parsed == name) {
                parsed_names.swap_remove(index);
                continue;
            }
            event.tools.push(ToolCall::with_command(
                name,
                input
                    .and_then(|value| value.get("command"))
                    .and_then(Value::as_str),
            ));
        }
    }
}

fn is_cursor_tool_call_kind(kind: &str) -> bool {
    matches!(
        kind,
        "tool_use" | "tool-use" | "toolCall" | "tool-call" | "tool_call"
    )
}

fn cursor_tool_input(value: &Value) -> Option<&Value> {
    value
        .get("input")
        .or_else(|| value.get("arguments"))
        .or_else(|| value.get("args"))
}

fn add_cursor_rich_result(value: &Value, role: Role, parts: &mut Vec<ContentPart>) {
    if role != Role::Tool {
        return;
    }
    let Some(result) = value.pointer("/providerOptions/cursor/highLevelToolCallResult") else {
        return;
    };
    let Some(blocks) = cursor_content(value).and_then(Value::as_array) else {
        return;
    };
    let results = blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool-result"))
        .collect::<Vec<_>>();
    let identity = match results.as_slice() {
        [block] => (
            block
                .get("toolName")
                .and_then(Value::as_str)
                .map(str::to_owned),
            block
                .get("toolCallId")
                .and_then(Value::as_str)
                .map(str::to_owned),
        ),
        _ => (None, None),
    };
    parts.push(
        ContentPart::new(
            ContentKind::ToolResult,
            serde_json::json!({"providerOptions": {"cursor": {"highLevelToolCallResult": result}}})
                .to_string(),
        )
        .with_tool_identity(identity.0, identity.1),
    );
}

fn is_cursor_tool_result_only(value: &Value) -> bool {
    let Some(Value::Array(blocks)) = cursor_content(value) else {
        return false;
    };
    !blocks.is_empty()
        && blocks.iter().all(|block| {
            matches!(
                block.get("type").and_then(Value::as_str),
                Some("tool_result" | "tool-result" | "command_output")
            )
        })
}

fn cursor_content_parts(value: &Value, role: Role) -> Vec<ContentPart> {
    let Some(content) = cursor_content(value) else {
        return Vec::new();
    };
    let Value::Array(blocks) = content else {
        return cursor_text_part(Some(content), role).into_iter().collect();
    };
    let mut parts = Vec::new();
    for block in blocks {
        collect_cursor_content_part(block, role, &mut parts);
    }
    parts
}

fn collect_cursor_content_part(value: &Value, role: Role, parts: &mut Vec<ContentPart>) {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "text" => {
            if let Some(text) = value.get("text").and_then(Value::as_str)
                && let Some(text) = cursor_text(text)
            {
                parts.push(
                    ContentPart::new(cursor_text_kind(role), text)
                        .with_authority(cursor_authority(role)),
                );
            }
        }
        "thinking" => {
            if let Some(text) = value.get("thinking").and_then(Value::as_str) {
                parts.push(
                    ContentPart::new(ContentKind::Thinking, text)
                        .with_authority(cursor_authority(role)),
                );
            }
        }
        kind if is_cursor_tool_call_kind(kind) => {
            let input = cursor_tool_input(value).and_then(compact_json_text);
            if let Some(input) = input {
                let name = value
                    .get("name")
                    .or_else(|| value.get("toolName"))
                    .or_else(|| value.get("tool"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let call_id = value
                    .get("id")
                    .or_else(|| value.get("toolCallId"))
                    .or_else(|| value.get("call_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                parts.push(
                    ContentPart::new(ContentKind::ToolInput, input)
                        .with_tool_identity(name, call_id)
                        .with_native_input_fields(
                            cursor_tool_input(value).expect("captured native input"),
                            if value.get("input").is_some() {
                                "/input"
                            } else if value.get("arguments").is_some() {
                                "/arguments"
                            } else {
                                "/args"
                            },
                            crate::analysis::jev_evidence::JevNativeFieldContainer::ToolBlock,
                        ),
                );
            }
        }
        "tool_result" | "tool-result" => {
            if let Some(result) = value.get("result") {
                parts.push(
                    ContentPart::new(
                        ContentKind::ToolResult,
                        compact_json_text(result).expect("JSON result serializes"),
                    )
                    .with_tool_identity(
                        value
                            .get("toolName")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        value
                            .get("toolCallId")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    ),
                );
                return;
            }
            if let Some(content) = value.get("content") {
                let text = content.as_str().map(str::to_owned).or_else(|| {
                    content.as_array().and_then(|blocks| {
                        blocks
                            .iter()
                            .map(|block| {
                                block
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .or_else(|| block.get("content").and_then(Value::as_str))
                            })
                            .collect::<Option<Vec<_>>>()
                            .map(|parts| parts.join("\n"))
                    })
                });
                if let Some(text) = text {
                    parts.push(
                        ContentPart::new(ContentKind::ToolResult, text).with_tool_identity(
                            value
                                .get("tool_name")
                                .or_else(|| value.get("toolName"))
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            value
                                .get("tool_call_id")
                                .or_else(|| value.get("toolCallId"))
                                .or_else(|| value.get("call_id"))
                                .or_else(|| value.get("callId"))
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        ),
                    );
                }
            }
            if value.get("content").is_none()
                && let Some(output) = value.get("output").and_then(Value::as_str)
            {
                parts.push(
                    ContentPart::new(ContentKind::ToolResult, output).with_tool_identity(
                        value
                            .get("tool_name")
                            .or_else(|| value.get("toolName"))
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        value
                            .get("tool_call_id")
                            .or_else(|| value.get("toolCallId"))
                            .or_else(|| value.get("call_id"))
                            .or_else(|| value.get("callId"))
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    ),
                );
            }
        }
        "command_output" => {
            if let Some(output) = value.get("output").and_then(Value::as_str) {
                parts.push(
                    ContentPart::new(ContentKind::ToolResult, output).with_tool_identity(
                        value
                            .get("tool_name")
                            .or_else(|| value.get("toolName"))
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        value
                            .get("tool_call_id")
                            .or_else(|| value.get("toolCallId"))
                            .or_else(|| value.get("call_id"))
                            .or_else(|| value.get("callId"))
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    ),
                );
            }
        }
        "redacted" => {}
        _ => {
            if let Some(text) = value.get("text").and_then(Value::as_str)
                && let Some(text) = cursor_text(text)
            {
                parts.push(
                    ContentPart::new(cursor_text_kind(role), text)
                        .with_authority(cursor_authority(role)),
                );
            }
        }
    }
}

fn cursor_text_part(value: Option<&Value>, role: Role) -> Option<ContentPart> {
    value
        .and_then(Value::as_str)
        .and_then(cursor_text)
        .map(|text| {
            ContentPart::new(cursor_text_kind(role), text).with_authority(cursor_authority(role))
        })
}

fn cursor_text_kind(role: Role) -> ContentKind {
    match role {
        Role::User => ContentKind::UserText,
        Role::Tool => ContentKind::ToolResult,
        Role::Assistant | Role::System => ContentKind::AssistantText,
    }
}

fn cursor_authority(role: Role) -> ContentAuthority {
    match role {
        Role::User => ContentAuthority::User,
        Role::Assistant => ContentAuthority::Assistant,
        Role::System => ContentAuthority::System,
        Role::Tool => ContentAuthority::Tool,
    }
}

fn cursor_text(text: &str) -> Option<String> {
    (!text.trim().is_empty() && text.trim() != "[REDACTED]").then(|| text.to_owned())
}

fn compact_json_text(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| serde_json::to_string(value).ok())
}

fn embedded_timestamp(value: &Value) -> Option<i64> {
    let content = value
        .pointer("/message/content")
        .or_else(|| value.get("content"))?;
    let text = match content {
        Value::String(text) => Some(text.as_str()),
        Value::Array(blocks) => blocks.iter().find_map(|block| {
            block
                .get("text")
                .and_then(Value::as_str)
                .or_else(|| block.as_str())
        }),
        _ => None,
    }?;
    let raw = text
        .split_once("<timestamp>")?
        .1
        .split_once("</timestamp>")?
        .0
        .trim();
    parse_ts(&Value::String(raw.to_string())).or_else(|| parse_cursor_verbose_timestamp(raw))
}

fn parse_cursor_verbose_timestamp(raw: &str) -> Option<i64> {
    let (_, rest) = raw.trim().split_once(", ")?;
    let (datetime, offset) = rest.rsplit_once(" (")?;
    let offset = parse_utc_offset(offset.strip_suffix(')')?)?;
    let mut parts = datetime.split(", ");
    let month_day = parts.next()?;
    let year = parts.next()?.parse::<i32>().ok()?;
    let clock = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let (month, day) = month_day.split_once(' ')?;
    let month = parse_month(month)?;
    let day = day.parse::<u8>().ok()?;
    let (time, period) = clock.split_once(' ')?;
    let (hour, minute) = time.split_once(':')?;
    let mut hour = hour.parse::<u8>().ok()?;
    let minute = minute.parse::<u8>().ok()?;
    match period {
        "AM" if hour == 12 => hour = 0,
        "PM" if hour < 12 => hour += 12,
        "AM" | "PM" => {}
        _ => return None,
    }
    let local = PrimitiveDateTime::new(
        Date::from_calendar_date(year, month, day).ok()?,
        Time::from_hms(hour, minute, 0).ok()?,
    );
    Some(local.assume_offset(offset).unix_timestamp_nanos() as i64 / 1_000_000)
}

fn parse_month(value: &str) -> Option<Month> {
    Some(match value {
        "Jan" | "January" => Month::January,
        "Feb" | "February" => Month::February,
        "Mar" | "March" => Month::March,
        "Apr" | "April" => Month::April,
        "May" => Month::May,
        "Jun" | "June" => Month::June,
        "Jul" | "July" => Month::July,
        "Aug" | "August" => Month::August,
        "Sep" | "September" => Month::September,
        "Oct" | "October" => Month::October,
        "Nov" | "November" => Month::November,
        "Dec" | "December" => Month::December,
        _ => return None,
    })
}

fn parse_utc_offset(value: &str) -> Option<UtcOffset> {
    let value = value.strip_prefix("UTC")?;
    if value.is_empty() {
        return UtcOffset::from_hms(0, 0, 0).ok();
    }
    let sign = match value.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let value = &value[1..];
    let (hours, minutes) = value.split_once(':').unwrap_or((value, "0"));
    UtcOffset::from_hms(
        sign * hours.parse::<i8>().ok()?,
        sign * minutes.parse::<i8>().ok()?,
        0,
    )
    .ok()
}
