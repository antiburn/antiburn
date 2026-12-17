//! Join evidence at original array indices before applying the conversation view.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, map::Entry};

use super::{
    CloudClient, Encoding, EvidenceArgs, EvidencePage, Fragment, MessageView, PageKind,
    array_index, fetch,
};
use crate::document::MAX_DOCUMENT_OUTPUT_BYTES;

#[cfg(test)]
#[path = "tests/full_tests.rs"]
mod tests;

pub(super) const LIMIT: &str =
    "output_limit: the session exceeds the size limit. Read individual pages with --evidence.";
const INVALID: &str = "evidence_unavailable: Cloud returned inconsistent document pages";
const MAX_PAGES: usize = 4096;

/// Keep the same origin, read token, identity and revision throughout the read.
/// Bound both the transfer and the final encoded output, including terminal escapes.
pub(super) async fn read(
    client: &CloudClient,
    mut first: EvidencePage,
    bytes: usize,
    view: MessageView,
) -> Result<EvidencePage, String> {
    let mut joined = Document::default();
    let mut remaining = MAX_DOCUMENT_OUTPUT_BYTES.checked_sub(bytes).ok_or(LIMIT)?;
    let mut visited = HashSet::new();
    let mut next = first.page.next_cursor.take();
    joined.add(&mut first)?;
    while let Some(cursor) = next {
        if !visited.insert(cursor.clone()) {
            return Err("invalid_continuation: Cloud repeated a document cursor".into());
        }
        if visited.len() >= MAX_PAGES {
            return Err(LIMIT.into());
        }
        let args = EvidenceArgs {
            continuation: Some(cursor),
            full: true,
            evidence: false,
            message_id: None,
            part_id: None,
        };
        let (mut page, bytes) = fetch(
            client,
            first.workspace_id,
            first.session_id,
            view,
            Some(first.revision),
            &args,
        )
        .await?;
        remaining = remaining.checked_sub(bytes).ok_or(LIMIT)?;
        if page.target.is_some() {
            return Err(INVALID.into());
        }
        next = page.page.next_cursor.take();
        joined.add(&mut page)?;
        first.stale |= page.stale;
        first.title = first.title.or(page.title);
        first.summary = first.summary.or(page.summary);
    }
    first.document = joined.finish()?;
    first.page.kind = PageKind::Complete;
    Ok(first)
}

/// Sparse pages can repeat a message with another slice of its parts. Store
/// original indices separately so a large gap never allocates empty entries.
#[derive(Default)]
struct Document {
    fields: Map<String, Value>,
    indices: HashMap<String, Vec<u32>>,
    partial: HashMap<String, (Encoding, String)>,
}

impl Document {
    fn add(&mut self, page: &mut EvidencePage) -> Result<(), &'static str> {
        let mut starts = HashMap::new();
        for range in page.page.ranges.drain(..) {
            if starts.insert(range.path, range.start).is_some() {
                return Err(INVALID);
            }
        }
        for (key, value) in std::mem::take(&mut page.document) {
            if !super::is_public_section(&key) {
                continue;
            }
            let mut path = format!("/{key}");
            let field = field_slot(self.fields.entry(key));
            merge(field, value, &mut path, &mut starts, &mut self.indices)?;
        }
        for fragment in page.page.fragments.drain(..) {
            self.fragment(fragment)?;
        }
        if !starts.is_empty() {
            return Err(INVALID);
        }
        Ok(())
    }

    fn fragment(&mut self, fragment: Fragment) -> Result<(), &'static str> {
        let Fragment {
            path,
            encoding,
            offset_bytes,
            data,
            complete,
        } = fragment;
        let (format, buffer) = self
            .partial
            .entry(path.clone())
            .or_insert_with(|| (encoding, String::new()));
        if format != &encoding || offset_bytes != buffer.len() || (!complete && data.is_empty()) {
            return Err(INVALID);
        }
        buffer.push_str(&data);
        if !complete {
            return Ok(());
        }
        let (format, buffer) = self.partial.remove(&path).ok_or(INVALID)?;
        let value = match format {
            Encoding::Utf8 => Value::String(buffer),
            Encoding::Json => serde_json::from_str(&buffer).map_err(|_| INVALID)?,
        };
        // A fragment may be the only item in a public array. Do not infer
        // containers inside arbitrary payloads from numeric keys.
        let mut tokens = path.split('/').skip(1).peekable();
        let root = tokens.next().ok_or(INVALID)?;
        let (mut current, mut vacant) = field_slot(self.fields.entry(root));
        let mut parent = format!("/{root}");
        while let Some(token) = tokens.next() {
            if vacant && parent == "/usage_evidence" && array_index(token).is_none() {
                *current = Value::Object(Map::new());
            } else if vacant
                && (matches!(
                    parent.as_str(),
                    "/messages"
                        | "/requests"
                        | "/response_cycles"
                        | "/context"
                        | "/usage_evidence"
                        | "/usage_evidence/summaries"
                ) || matches!(
                    parent.split('/').collect::<Vec<_>>().as_slice(),
                    ["", "messages", _, "parts"]
                ))
            {
                *current = Value::Array(Vec::new());
                self.indices.insert(parent.clone(), Vec::new());
            }
            (current, vacant) = match current {
                Value::Object(fields) => {
                    field_slot(fields.entry(token.replace("~1", "/").replace("~0", "~")))
                }
                Value::Array(items) => {
                    let index = array_index(token).ok_or(INVALID)?;
                    let positions = self.indices.get_mut(&parent).ok_or(INVALID)?;
                    match positions.binary_search(&index) {
                        Ok(slot) => (&mut items[slot], false),
                        Err(slot) if slot == items.len() && tokens.peek().is_none() => {
                            positions.push(index);
                            items.push(Value::Null);
                            (&mut items[slot], true)
                        }
                        _ => return Err(INVALID),
                    }
                }
                _ => return Err(INVALID),
            };
            parent.push('/');
            parent.push_str(token);
        }
        if !vacant {
            return Err(INVALID);
        }
        merge(
            (current, vacant),
            value,
            &mut parent,
            &mut HashMap::new(),
            &mut self.indices,
        )
    }

    fn finish(self) -> Result<Map<String, Value>, &'static str> {
        if !self.partial.is_empty()
            || self
                .fields
                .get("version")
                .is_some_and(|version| version != 1)
        {
            return Err(INVALID);
        }
        if let Some(messages) = self.fields.get("messages") {
            let mut ids = HashSet::new();
            for message in messages.as_array().ok_or(INVALID)? {
                let id = message["message_id"].as_str().ok_or(INVALID)?;
                if id.is_empty() || !ids.insert(id) {
                    return Err(INVALID);
                }
                let mut parts = HashSet::new();
                if let Some(items) = message.get("parts") {
                    for part in items.as_array().ok_or(INVALID)? {
                        let id = part["part_id"].as_str().ok_or(INVALID)?;
                        if id.is_empty() || !parts.insert(id) {
                            return Err(INVALID);
                        }
                    }
                }
            }
        }
        Ok(self.fields)
    }
}

fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// A new slot uses null until merge fills it. An existing null is a supplied value.
fn field_slot(entry: Entry<'_>) -> (&mut Value, bool) {
    match entry {
        Entry::Occupied(field) => (field.into_mut(), false),
        Entry::Vacant(field) => (field.insert(Value::Null), true),
    }
}

/// Only identical leaves may overlap. Resolve nested ranges against their
/// original path, even when a filtered view skips earlier array elements.
fn merge(
    (dest, vacant): (&mut Value, bool),
    value: Value,
    path: &mut String,
    starts: &mut HashMap<String, u32>,
    indices: &mut HashMap<String, Vec<u32>>,
) -> Result<(), &'static str> {
    let length = path.len();
    match value {
        Value::Object(fields) => {
            if vacant {
                *dest = Value::Object(Map::new());
            }
            let object = dest.as_object_mut().ok_or(INVALID)?;
            for (key, value) in fields {
                path.push('/');
                path.push_str(&escape(&key));
                merge(field_slot(object.entry(key)), value, path, starts, indices)?;
                path.truncate(length);
            }
        }
        Value::Array(values) => {
            if vacant {
                *dest = Value::Array(Vec::new());
            }
            let array = dest.as_array_mut().ok_or(INVALID)?;
            let start = starts.remove(path.as_str()).unwrap_or(0);
            let mut positions = indices.remove(path.as_str()).unwrap_or_default();
            for (offset, value) in values.into_iter().enumerate() {
                let index = start
                    .checked_add(u32::try_from(offset).map_err(|_| INVALID)?)
                    .ok_or(INVALID)?;
                let slot = match positions.binary_search(&index) {
                    Ok(slot) => (&mut array[slot], false),
                    Err(slot) if slot == array.len() => {
                        positions.push(index);
                        array.push(Value::Null);
                        (&mut array[slot], true)
                    }
                    _ => return Err(INVALID),
                };
                path.push('/');
                path.push_str(&index.to_string());
                merge(slot, value, path, starts, indices)?;
                path.truncate(length);
            }
            indices.insert(path.clone(), positions);
        }
        leaf if vacant || *dest == leaf => *dest = leaf,
        _ => return Err(INVALID),
    }
    Ok(())
}
