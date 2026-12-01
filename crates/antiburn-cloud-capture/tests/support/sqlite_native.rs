use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::collections::{BTreeSet, VecDeque};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum NativeCell {
    Null,
    Integer(i64),
    Real(u64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeColumn {
    pub(super) name: String,
    pub(super) declared_type: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct NativeTable {
    pub(super) name: String,
    pub(super) columns: Vec<NativeColumn>,
    pub(super) key_columns: Vec<usize>,
    pub(super) order_columns: Vec<usize>,
    pub(super) rows: Vec<Vec<NativeCell>>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Envelope {
    Header {
        format: String,
        version: u32,
        text_encoding: String,
    },
    Table {
        name: String,
        columns: Vec<NativeColumn>,
        key_columns: Vec<usize>,
        order_columns: Vec<usize>,
    },
    Row,
    Cell {
        r#type: String,
        decimal: Option<String>,
        bits: Option<String>,
        bytes: Option<u64>,
    },
    Data {
        base64: String,
    },
    RowEnd,
    End,
}

/// This oracle reads envelopes only. It neither uses writer helpers nor imports
/// cells into SQLite, where column affinity could change their storage class.
pub(super) fn decode(bytes: &[u8]) -> std::result::Result<(String, Vec<NativeTable>), String> {
    if !bytes.ends_with(b"\n") {
        return Err("missing final LF".into());
    }
    let mut records = VecDeque::new();
    for line in bytes[..bytes.len() - 1].split(|byte| *byte == b'\n') {
        if line.is_empty() || line.len() + 1 > 65_536 {
            return Err("invalid envelope length".into());
        }
        let envelope: Envelope = serde_json::from_slice(line).map_err(|error| error.to_string())?;
        let object: serde_json::Value =
            serde_json::from_slice(line).map_err(|error| error.to_string())?;
        let expected: &[&str] = match &envelope {
            Envelope::Header { .. } => &["kind", "format", "version", "text_encoding"],
            Envelope::Table { .. } => &["kind", "name", "columns", "key_columns", "order_columns"],
            Envelope::Row | Envelope::RowEnd | Envelope::End => &["kind"],
            Envelope::Data { .. } => &["kind", "base64"],
            Envelope::Cell { r#type, .. } => match r#type.as_str() {
                "null" => &["kind", "type"],
                "integer" => &["kind", "type", "decimal"],
                "real" => &["kind", "type", "bits"],
                "text" | "blob" => &["kind", "type", "bytes"],
                _ => return Err("unknown cell type".into()),
            },
        };
        let keys: BTreeSet<_> = object
            .as_object()
            .ok_or("not an object")?
            .keys()
            .map(String::as_str)
            .collect();
        if keys != expected.iter().copied().collect() {
            return Err("invalid envelope fields".into());
        }
        records.push_back(envelope);
    }
    let encoding = match records.pop_front() {
        Some(Envelope::Header {
            format,
            version: 1,
            text_encoding,
        }) if format == "antiburn-sqlite-native"
            && matches!(text_encoding.as_str(), "UTF-8" | "UTF-16le" | "UTF-16be") =>
        {
            text_encoding
        }
        _ => return Err("missing or invalid header".into()),
    };
    let mut tables = Vec::new();
    let mut names = BTreeSet::new();
    loop {
        let mut table = match records.pop_front() {
            Some(Envelope::Table {
                name,
                columns,
                key_columns,
                order_columns,
            }) => {
                if !names.insert(name.to_ascii_lowercase()) || columns.is_empty() {
                    return Err("invalid table declaration".into());
                }
                let mut column_names = BTreeSet::new();
                if columns
                    .iter()
                    .any(|column| !column_names.insert(column.name.to_ascii_lowercase()))
                {
                    return Err("duplicate column".into());
                }
                for indices in [&key_columns, &order_columns] {
                    let distinct: BTreeSet<_> = indices.iter().copied().collect();
                    if distinct.len() != indices.len()
                        || indices.iter().any(|index| *index >= columns.len())
                    {
                        return Err("invalid column index".into());
                    }
                }
                NativeTable {
                    name,
                    columns,
                    key_columns,
                    order_columns,
                    rows: Vec::new(),
                }
            }
            Some(Envelope::End) if records.is_empty() => return Ok((encoding, tables)),
            _ => return Err("expected table or final end".into()),
        };
        while matches!(records.front(), Some(Envelope::Row)) {
            records.pop_front();
            let mut cells = Vec::new();
            for _ in &table.columns {
                let Some(Envelope::Cell {
                    r#type,
                    decimal,
                    bits,
                    bytes,
                }) = records.pop_front()
                else {
                    return Err("missing cell".into());
                };
                let cell = match r#type.as_str() {
                    "null" if decimal.is_none() && bits.is_none() && bytes.is_none() => {
                        NativeCell::Null
                    }
                    "integer" if bits.is_none() && bytes.is_none() => {
                        let decimal = decimal.ok_or("missing integer")?;
                        let integer: i64 = decimal.parse().map_err(|_| "invalid integer")?;
                        if integer.to_string() != decimal {
                            return Err("noncanonical integer".into());
                        }
                        NativeCell::Integer(integer)
                    }
                    "real" if decimal.is_none() && bytes.is_none() => {
                        let bits = bits.ok_or("missing real")?;
                        if bits.len() != 16
                            || !bits
                                .bytes()
                                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                        {
                            return Err("invalid real bits".into());
                        }
                        NativeCell::Real(
                            u64::from_str_radix(&bits, 16).map_err(|_| "invalid real")?,
                        )
                    }
                    "text" | "blob" if decimal.is_none() && bits.is_none() => {
                        let mut remaining = bytes.ok_or("missing byte length")?;
                        let mut decoded = Vec::new();
                        while remaining != 0 {
                            let Some(Envelope::Data { base64 }) = records.pop_front() else {
                                return Err("missing cell data".into());
                            };
                            let fragment =
                                STANDARD.decode(&base64).map_err(|_| "invalid base64")?;
                            if fragment.len() as u64 != remaining.min(32_768)
                                || STANDARD.encode(&fragment) != base64
                            {
                                return Err("invalid fragment length or padding".into());
                            }
                            remaining -= fragment.len() as u64;
                            decoded.extend_from_slice(&fragment);
                        }
                        if r#type == "text" {
                            NativeCell::Text(decoded)
                        } else {
                            NativeCell::Blob(decoded)
                        }
                    }
                    _ => return Err("invalid cell".into()),
                };
                cells.push(cell);
            }
            if !matches!(records.pop_front(), Some(Envelope::RowEnd)) {
                return Err("missing row_end".into());
            }
            table.rows.push(cells);
        }
        tables.push(table);
    }
}
