//! Read independent, bounded JSONL batches. The full read uses the same batch
//! boundaries so that the local reader assigns the same IDs in either mode.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
};

use antiburn_local::{
    analysis::{ClaudeSessionReader, MAX_RECORD_BYTES},
    discovery::SourceStat,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    LocalSource, MessageView, Path, Projection, RawSource, SessionDocument, SessionInput,
    SourceFormat, local_document, open_file, visit_source,
};

const BATCH_BYTES: usize = 1024 * 1024;
const BATCH_RECORDS: usize = 256;
const PREFIX_BYTES: u64 = 16 * 1024 * 1024;
const FULL_UUID_LIMIT: usize = 65_536;
pub(super) const RESTART: &str = "source_changed: the local source changed or the continuation is invalid for this session and message view; restart get without --continuation";
const READ_ERROR: &str =
    "could not read the local session file; restart get without --continuation";

/// Local pages contain whole messages, so no fragment coordinates are needed.
#[derive(Serialize)]
pub(crate) struct LocalPage {
    pub(crate) kind: &'static str,
    pub(crate) next_cursor: Option<String>,
    ranges: [MessageRange; 1],
    fragments: [(); 0],
}

#[derive(Serialize)]
struct MessageRange {
    path: &'static str,
    start: u64,
}

impl LocalPage {
    pub(super) fn new(start: u64, continued: bool, next_cursor: Option<String>) -> Self {
        Self {
            kind: if continued || next_cursor.is_some() {
                "segment"
            } else {
                "complete"
            },
            next_cursor,
            ranges: [MessageRange {
                path: "/messages",
                start,
            }],
            fragments: [],
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Boundary {
    offset: u64,
    draining: bool,
}

/// A prefix check can span requests. Store only line numbers of confirmed
/// replays, never the UUIDs or text. Each bit corresponds to one batch line.
#[derive(Default)]
struct Position {
    source: Boundary,
    message: u64,
    prefix: Boundary,
    replays: [u128; BATCH_RECORDS / 128],
}

impl Position {
    fn encode(&self, binding: &[u8]) -> String {
        let prefix = format!(
            "local2.{}.{}.{}.{}.{}.{:x}.{:x}",
            self.source.offset,
            self.source.draining,
            self.message,
            self.prefix.offset,
            self.prefix.draining,
            self.replays[0],
            self.replays[1],
        );
        let digest = Sha256::new()
            .chain_update(binding)
            .chain_update(&prefix)
            .finalize();
        let checksum: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("{prefix}.{checksum}")
    }

    fn decode(cursor: &str, binding: &[u8], length: u64) -> Result<Self, String> {
        let mut fields = cursor.split('.').skip(1);
        let mut next = || fields.next().ok_or(RESTART);
        let position = Self {
            source: Boundary {
                offset: next()?.parse().map_err(|_| RESTART)?,
                draining: next()?.parse().map_err(|_| RESTART)?,
            },
            message: next()?.parse().map_err(|_| RESTART)?,
            prefix: Boundary {
                offset: next()?.parse().map_err(|_| RESTART)?,
                draining: next()?.parse().map_err(|_| RESTART)?,
            },
            replays: [
                u128::from_str_radix(next()?, 16).map_err(|_| RESTART)?,
                u128::from_str_radix(next()?, 16).map_err(|_| RESTART)?,
            ],
        };
        let offset = position.source.offset;
        if offset == 0
            || offset >= length
            || position.message > offset
            || position.prefix.offset > offset
            || cursor != position.encode(binding)
        {
            return Err(RESTART.into());
        }
        Ok(position)
    }
}

/// Use the open handle's file ID and change time, including on Windows.
fn binding(
    source: &LocalSource,
    view: MessageView,
    file: &File,
    length: u64,
) -> Result<Vec<u8>, String> {
    let stat = SourceStat::from_open_std_file(file).ok_or(READ_ERROR)?;
    if stat.size != length {
        return Err(RESTART.into());
    }
    serde_json::to_vec(&(
        &source.identity,
        &source.label,
        &source.title,
        view,
        stat.identity.ok_or(READ_ERROR)?,
        stat.size,
        stat.modified_nanos.ok_or(READ_ERROR)?,
        stat.changed_nanos.ok_or(READ_ERROR)?,
    ))
    .map_err(|_| READ_ERROR.into())
}

pub(super) fn read_claude(
    source: LocalSource,
    view: MessageView,
    continuation: Option<&str>,
    full: bool,
) -> Result<SessionDocument, String> {
    let path = Path::new(&source.label);
    let (mut file, before) = open_file(path).map_err(|error| {
        if continuation.is_some() {
            RESTART.into()
        } else {
            error
        }
    })?;
    let version = binding(&source, view, &file, before.len())?;
    let mut position = if let Some(cursor) = continuation {
        if full {
            return Err(RESTART.into());
        }
        let position = Position::decode(cursor, &version, before.len())?;
        file.seek(SeekFrom::Start(position.source.offset - 1))
            .map_err(|_| RESTART)?;
        let mut delimiter = [0];
        file.read_exact(&mut delimiter).map_err(|_| RESTART)?;
        if (delimiter[0] == b'\n') == position.source.draining {
            return Err(RESTART.into());
        }
        position
    } else {
        Position::default()
    };
    let mut input = SessionInput {
        agent: source.identity.agent.clone(),
        session_id: source.identity.session_id.clone(),
        source: RawSource::Jsonl(String::new()),
        source_format: SourceFormat::ClaudeJsonl,
        fork_parent_session_id: None,
    };
    let mut sink = Projection {
        first_message: position.message,
        ..Projection::default()
    };
    let mut incomplete = false;
    let mut seen = HashSet::new();
    while position.source.offset < before.len() {
        let mut end = position.source;
        let mut batch = read_batch(
            &mut reader_at(&mut file, end.offset, before.len())?,
            &mut end,
            before.len(),
        )?;
        // A full read can keep a bounded UUID set in this process. Once it
        // fills, use the same exact prefix check as a separate CLI request.
        if full && seen.len() <= FULL_UUID_LIMIT - BATCH_RECORDS {
            batch.content = batch
                .content
                .split_inclusive('\n')
                .filter(|line| {
                    ClaudeSessionReader::replay_uuid(line).is_none_or(|uuid| seen.insert(uuid))
                })
                .collect();
        } else if !remove_replays(&mut file, &mut batch.content, &mut position, full)? {
            break;
        }
        position.source = end;
        position.prefix = Boundary::default();
        position.replays.fill(0);
        incomplete |= batch.incomplete;
        sink.partial |= batch.incomplete || batch.oversized;
        sink.record_oversized |= batch.oversized;
        input.source = RawSource::Jsonl(batch.content);
        visit_source(&input, None, &mut sink)?;
        if sink.capacity_exceeded {
            return Err(if full {
                "local session document exceeds the size limit; rerun get without --full to read pages"
            } else {
                "local session record exceeds the document size limit"
            }.into());
        }
        if !full {
            break;
        }
    }
    let (after, _) = open_file(path).map_err(|_| RESTART)?;
    if binding(&source, view, &after, before.len())? != version {
        return Err(RESTART.into());
    }
    if sink.messages.is_empty() && continuation.is_none() && position.source.offset == before.len()
    {
        if incomplete {
            return Err("the local session file has an incomplete record; try again".into());
        }
        if !sink.record_oversized {
            return Err("the local session source has no supported message content".into());
        }
    }
    position.message += sink.messages.len() as u64;
    let next_cursor = (position.source.offset < before.len()).then(|| position.encode(&version));
    let page = LocalPage::new(sink.first_message, continuation.is_some(), next_cursor);
    Ok(local_document(
        input,
        source.identity.environment_key,
        source.title,
        sink,
        view,
        page,
    ))
}

fn reader_at(file: &mut File, offset: u64, end: u64) -> Result<impl BufRead + '_, String> {
    file.seek(SeekFrom::Start(offset)).map_err(|_| READ_ERROR)?;
    Ok(BufReader::new(file.take(end - offset)))
}

/// Check only UUIDs from this batch. A bounded prefix scan can return an
/// empty page with a continuation; do not emit a message until its first
/// occurrence is known. The engine handles repeats within the batch.
fn remove_replays(
    file: &mut File,
    content: &mut String,
    position: &mut Position,
    full: bool,
) -> Result<bool, String> {
    let end = position.source.offset;
    if end == 0 || content.is_empty() {
        return Ok(true);
    }
    let mut candidates = HashMap::<u128, Vec<usize>>::new();
    for (index, record) in content.lines().enumerate() {
        if position.replays[index / 128] & (1 << (index % 128)) == 0
            && let Some(uuid) = ClaudeSessionReader::replay_uuid(record)
        {
            candidates.entry(uuid).or_default().push(index);
        }
    }
    let start = position.prefix.offset;
    let mut reader = reader_at(file, start, end)?;
    while !candidates.is_empty() && position.prefix.offset < end {
        if !full && position.prefix.offset - start >= PREFIX_BYTES {
            return Ok(false);
        }
        let earlier = read_batch(&mut reader, &mut position.prefix, end)?;
        for uuid in earlier
            .content
            .lines()
            .filter_map(ClaudeSessionReader::replay_uuid)
        {
            if let Some(indices) = candidates.remove(&uuid) {
                for index in indices {
                    position.replays[index / 128] |= 1 << (index % 128);
                }
            }
        }
    }
    if position.replays.iter().any(|word| *word != 0) {
        *content = content
            .split_inclusive('\n')
            .enumerate()
            .filter_map(|(index, line)| {
                (position.replays[index / 128] & (1 << (index % 128)) == 0).then_some(line)
            })
            .collect();
    }
    Ok(true)
}

#[derive(Default)]
struct Batch {
    content: String,
    oversized: bool,
    incomplete: bool,
}

/// Read up to one extra record after the byte target. A record larger than
/// the engine limit drains in bounded chunks. Never parse its suffix.
fn read_batch(
    reader: &mut impl BufRead,
    boundary: &mut Boundary,
    length: u64,
) -> Result<Batch, String> {
    let mut batch = Batch::default();
    let mut line = Vec::new();
    let start = boundary.offset;
    for _ in 0..BATCH_RECORDS {
        if boundary.offset == length || boundary.offset - start >= BATCH_BYTES as u64 {
            break;
        }
        line.clear();
        let bytes = reader
            .take(MAX_RECORD_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| READ_ERROR)?;
        if bytes == 0 {
            return Err(RESTART.into());
        }
        boundary.offset += bytes as u64;
        if boundary.draining || bytes > MAX_RECORD_BYTES && line.last() != Some(&b'\n') {
            batch.oversized = true;
            boundary.draining = line.last() != Some(&b'\n');
            continue;
        }
        if line.last() != Some(&b'\n') {
            if !std::str::from_utf8(&line).is_ok_and(|text| {
                text.trim_start().starts_with('{')
                    && serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
            }) {
                batch.incomplete = true;
                break;
            }
            line.push(b'\n');
        }
        batch.content.push_str(
            std::str::from_utf8(&line).map_err(|_| "the local session source is not UTF-8")?,
        );
    }
    Ok(batch)
}
