use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, types::ValueRef};
use serde::Deserialize;
use std::collections::BTreeSet;

// Use the limits in docs/cloud/sqlite-native.md so writer changes cannot
// silently change what the decoder accepts.
const MAX_ENVELOPE_BYTES_WITH_LF: usize = 65_536;
const FRAGMENT_BYTES: u64 = 32_768;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum NativeCell {
    Null,
    Integer(i64),
    Real(u64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

impl From<ValueRef<'_>> for NativeCell {
    fn from(value: ValueRef<'_>) -> Self {
        match value {
            ValueRef::Null => Self::Null,
            ValueRef::Integer(value) => Self::Integer(value),
            ValueRef::Real(value) => Self::Real(value.to_bits()),
            ValueRef::Text(bytes) => Self::Text(bytes.to_vec()),
            ValueRef::Blob(bytes) => Self::Blob(bytes.to_vec()),
        }
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeColumn {
    pub(super) name: String,
    pub(super) declared_type: String,
}

/// Read column names and declared types in SQLite column order.
pub(super) fn observable_columns(connection: &Connection, table: &str) -> Vec<NativeColumn> {
    connection
        .prepare("SELECT name, type FROM pragma_table_info(?1) ORDER BY cid")
        .unwrap()
        .query_map([table], |row| {
            Ok(NativeColumn {
                name: row.get(0)?,
                declared_type: row.get(1)?,
            })
        })
        .unwrap()
        .map(|column| column.unwrap())
        .collect()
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
    Row {},
    Cell(Cell),
    Data {
        base64: String,
    },
    RowEnd {},
    End {},
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Cell {
    Null {},
    Integer { decimal: String },
    Real { bits: String },
    Text { bytes: u64 },
    Blob { bytes: u64 },
}

/// Decode the stream without writer helpers or SQLite column affinity.
pub(super) fn decode(bytes: &[u8]) -> std::result::Result<(String, Vec<NativeTable>), String> {
    let bytes = bytes.strip_suffix(b"\n").ok_or("missing final LF")?;
    let mut records = bytes
        .split(|byte| *byte == b'\n')
        .map(|line| {
            if line.is_empty() || line.len() + 1 > MAX_ENVELOPE_BYTES_WITH_LF {
                return Err("invalid envelope length".into());
            }
            // Serde also accepts arrays for internally tagged enums.
            if !line.trim_ascii_start().starts_with(b"{") {
                return Err("expected an envelope object".into());
            }
            serde_json::from_slice::<Envelope>(line).map_err(|error| error.to_string())
        })
        .peekable();
    let encoding = match records.next().transpose()? {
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
        let mut table = match records.next().transpose()? {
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
            Some(Envelope::End {}) if records.next().is_none() => return Ok((encoding, tables)),
            _ => return Err("expected table or final end".into()),
        };
        while matches!(records.peek(), Some(Ok(Envelope::Row {}))) {
            records.next();
            let mut cells = Vec::new();
            for _ in &table.columns {
                let Some(Envelope::Cell(cell)) = records.next().transpose()? else {
                    return Err("missing cell".into());
                };
                let cell = match cell {
                    Cell::Null {} => NativeCell::Null,
                    Cell::Integer { decimal } => {
                        let integer: i64 = decimal.parse().map_err(|_| "invalid integer")?;
                        if integer.to_string() != decimal {
                            return Err("noncanonical integer".into());
                        }
                        NativeCell::Integer(integer)
                    }
                    Cell::Real { bits } => {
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
                    Cell::Text { bytes } | Cell::Blob { bytes } => {
                        let mut remaining = bytes;
                        let mut decoded = Vec::new();
                        while remaining != 0 {
                            let Some(Envelope::Data { base64 }) = records.next().transpose()?
                            else {
                                return Err("missing cell data".into());
                            };
                            let fragment =
                                STANDARD.decode(&base64).map_err(|_| "invalid base64")?;
                            if fragment.len() as u64 != remaining.min(FRAGMENT_BYTES)
                                || STANDARD.encode(&fragment) != base64
                            {
                                return Err("invalid fragment length or padding".into());
                            }
                            remaining -= fragment.len() as u64;
                            decoded.extend_from_slice(&fragment);
                        }
                        if matches!(cell, Cell::Text { .. }) {
                            NativeCell::Text(decoded)
                        } else {
                            NativeCell::Blob(decoded)
                        }
                    }
                };
                cells.push(cell);
            }
            if !matches!(records.next().transpose()?, Some(Envelope::RowEnd {})) {
                return Err("missing row_end".into());
            }
            table.rows.push(cells);
        }
        tables.push(table);
    }
}
