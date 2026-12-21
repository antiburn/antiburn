//! Storage-neutral source identity and version values.

use super::SessionSource;
use crate::analysis::SourceFormat;
use crate::model::AgentKind;
use crate::platform::environment::DiscoveryEnvironment;
use rusqlite::Connection;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const FINGERPRINT_HEAD_BYTES: usize = 64 * 1024;

/// Fingerprint a Claude child sidecar with reads bounded to the metadata parser's 64 KiB limit.
pub fn claude_sidecar_fingerprint(transcript: &Path) -> std::io::Result<String> {
    use std::io::Read;

    let file = match crate::discovery::source_fs::open(transcript.with_extension("meta.json")) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok("missing".to_owned());
        }
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::other(
            "Claude sidecar is not a regular file",
        ));
    }
    let stat = SourceStat::from_open_std_metadata(&file, &metadata);
    let mut bytes = Vec::new();
    file.take(FINGERPRINT_HEAD_BYTES as u64)
        .read_to_end(&mut bytes)?;
    Ok(FingerprintInputs {
        stat,
        head_hash: Some(head_hash_of(&bytes)),
    }
    .fingerprint())
}

pub(crate) fn provider_db_fingerprint(latest: u64, rows: u64) -> String {
    format!("sv1:db:{latest}:{rows}")
}

pub(crate) fn devin_provider_db_fingerprint(latest: u64, rows: u64) -> String {
    format!("sv2:devin:{latest}:{rows}")
}

pub(crate) const DEVIN_ACP_MAX_FILES: usize = 64;
pub(crate) const DEVIN_ACP_MAX_BYTES_PER_FILE: u64 = 4 * 1024 * 1024;
pub(crate) const DEVIN_ACP_MAX_RECORDS: usize = 4096;
pub(crate) const DEVIN_SQLITE_MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const DEVIN_SQLITE_MAX_ROWS: usize = 100_000;

#[derive(Debug, Clone)]
pub(crate) struct DevinAcpCompanion {
    pub parent_session_id: String,
    pub call_id: String,
    pub child_id: String,
    pub model: Option<String>,
    pub status: Option<String>,
}

pub(crate) fn devin_acp_companion_records(
    db_path: &Path,
    keys: &HashSet<(String, String, String)>,
) -> (Vec<DevinAcpCompanion>, bool) {
    devin_acp_companion_records_in(&devin_acp_directories(db_path), keys)
}

fn devin_acp_companion_records_in(
    directories: &[std::path::PathBuf],
    keys: &HashSet<(String, String, String)>,
) -> (Vec<DevinAcpCompanion>, bool) {
    let mut records = Vec::new();
    let mut scanned_files = 0;
    let mut partial = false;
    'directories: for directory in directories {
        let entries = match crate::discovery::source_fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                partial = true;
                continue;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                partial = true;
                continue;
            };
            if records.len() >= DEVIN_ACP_MAX_RECORDS || scanned_files >= DEVIN_ACP_MAX_FILES {
                partial = true;
                break 'directories;
            }
            let path = entry.path();
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if !(name.ends_with(".json") || name.ends_with(".ndjson")) {
                continue;
            }
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => {
                    partial = true;
                    continue;
                }
            };
            if file_type.is_symlink() {
                partial = true;
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            scanned_files += 1;
            let file = match crate::discovery::source_fs::open(path) {
                Ok(file) => file,
                Err(_) => {
                    partial = true;
                    continue;
                }
            };
            match file.metadata() {
                Ok(metadata) if metadata.len() > DEVIN_ACP_MAX_BYTES_PER_FILE => partial = true,
                Ok(_) => {}
                Err(_) => {
                    partial = true;
                    continue;
                }
            }
            let mut reader = BufReader::new(file).take(DEVIN_ACP_MAX_BYTES_PER_FILE);
            let mut line = Vec::new();
            loop {
                line.clear();
                let read = match reader.read_until(b'\n', &mut line) {
                    Ok(read) => read,
                    Err(_) => {
                        partial = true;
                        break;
                    }
                };
                if read == 0 {
                    break;
                }
                let terminated = line.last() == Some(&b'\n');
                if !terminated && read as u64 == DEVIN_ACP_MAX_BYTES_PER_FILE {
                    partial = true;
                }
                let line = line.strip_suffix(b"\n").unwrap_or(&line);
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
                    continue;
                };
                if value.get("schema").and_then(serde_json::Value::as_u64) != Some(6)
                    && value.get("version").and_then(serde_json::Value::as_u64) != Some(6)
                {
                    continue;
                }
                let Some(child_id) =
                    acp_string_field(&value, &["childAgentId", "child_agent_id", "agentId"])
                else {
                    continue;
                };
                let Some(parent_session_id) = acp_string_field(
                    &value,
                    &["parentSessionId", "parent_session_id", "sessionId"],
                ) else {
                    continue;
                };
                let Some(call_id) = acp_string_field(&value, &["toolCallId", "tool_call_id"])
                else {
                    continue;
                };
                if !keys.contains(&(parent_session_id.clone(), call_id.clone(), child_id.clone())) {
                    continue;
                }
                records.push(DevinAcpCompanion {
                    parent_session_id,
                    call_id,
                    child_id,
                    model: acp_string_field(
                        &value,
                        &["model", "modelId", "model_id", "generationModel"],
                    ),
                    status: acp_string_field(&value, &["status", "stopReason", "stop_reason"]),
                });
            }
            if records.len() >= DEVIN_ACP_MAX_RECORDS {
                partial = true;
                break 'directories;
            }
        }
    }
    (records, partial)
}

fn devin_acp_directories(db_path: &Path) -> Vec<std::path::PathBuf> {
    let Some(cli_root) = db_path.parent() else {
        return Vec::new();
    };
    let mut directories = vec![
        cli_root.join("acp-messages"),
        cli_root.join("User").join("acp-messages"),
    ];
    if let Some(home) = crate::discovery::home_dir() {
        directories.push(
            home.join(".config")
                .join("devin")
                .join("User")
                .join("acp-messages"),
        );
        directories.push(
            home.join("Library")
                .join("Application Support")
                .join("Devin")
                .join("User")
                .join("acp-messages"),
        );
    }
    directories
}

fn acp_string_field(value: &serde_json::Value, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        value
            .get(*name)
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

/// Hash every Devin row that the reader uses to select and normalize a
/// session. The row order is explicit so the value is stable across SQLite
/// snapshots and does not depend on HashMap iteration.
pub(crate) fn devin_content_fingerprint(
    connection: &Connection,
    db_path: &Path,
    session_id: &str,
) -> Option<u64> {
    let queries = [
        "SELECT id, working_directory, model, main_chain_id, hidden, created_at, last_activity_at FROM sessions WHERE id = ?1",
        "SELECT id, model FROM sessions WHERE id IN (SELECT child_agent_id FROM subagent_heads WHERE session_id = ?1) ORDER BY id",
        "SELECT node_id, parent_node_id, session_id, raw_message, created_at FROM message_nodes WHERE session_id = ?1 OR (session_id, node_id) IN (SELECT child_agent_id, child_chain_node_id FROM subagent_heads WHERE session_id = ?1) ORDER BY session_id, node_id",
        "SELECT session_id, tool_call_id, child_agent_id, child_chain_node_id FROM subagent_heads WHERE session_id = ?1 ORDER BY tool_call_id, child_agent_id",
        "SELECT session_id, tool_call_id, state FROM tool_call_state WHERE session_id = ?1 ORDER BY tool_call_id",
    ];
    let mut fingerprint = Fnv1a64::default();
    let mut partial = false;
    for query in queries {
        let mut statement = connection.prepare(query).ok()?;
        let columns = statement.column_count();
        let mut rows = statement.query([session_id]).ok()?;
        let mut row_count = 0;
        while let Some(row) = rows.next().ok()? {
            if row_count == DEVIN_SQLITE_MAX_ROWS {
                partial = true;
                break;
            }
            row_count += 1;
            for index in 0..columns {
                let value = row.get_ref(index).ok()?;
                write_bounded_sqlite_value(&mut fingerprint, value);
            }
            fingerprint.write(b"\n");
        }
    }
    let mut keys = HashSet::new();
    let mut statement = connection
        .prepare(
            "SELECT session_id, tool_call_id, child_agent_id FROM subagent_heads
             WHERE session_id = ?1 ORDER BY tool_call_id, child_agent_id",
        )
        .ok()?;
    let mut rows = statement.query([session_id]).ok()?;
    let mut key_count = 0;
    while let Some(row) = rows.next().ok()? {
        if key_count == DEVIN_SQLITE_MAX_ROWS {
            partial = true;
            break;
        }
        key_count += 1;
        keys.insert((row.get(0).ok()?, row.get(1).ok()?, row.get(2).ok()?));
    }
    let (mut companions, acp_partial) = devin_acp_companion_records(db_path, &keys);
    companions.sort_by_key(|companion| {
        (
            companion.parent_session_id.clone(),
            companion.call_id.clone(),
            companion.child_id.clone(),
            companion.model.clone(),
            companion.status.clone(),
        )
    });
    for companion in companions {
        fingerprint
            .write_fmt(format_args!("{companion:?}\0"))
            .ok()?;
        fingerprint.write(b"\n");
    }
    if partial {
        fingerprint.write(b"sqlite-scan-partial\n");
    }
    if acp_partial {
        fingerprint.write(b"acp-scan-partial\n");
    }
    Some(fingerprint.finish())
}

fn write_bounded_sqlite_value(fingerprint: &mut Fnv1a64, value: rusqlite::types::ValueRef<'_>) {
    match value {
        rusqlite::types::ValueRef::Text(bytes) if bytes.len() > DEVIN_SQLITE_MAX_TEXT_BYTES => {
            let end = bytes.len().min(DEVIN_SQLITE_MAX_TEXT_BYTES);
            fingerprint.write(&bytes[..end]);
            fingerprint
                .write_fmt(format_args!(":truncated:{}\0", bytes.len()))
                .ok();
        }
        _ => {
            fingerprint.write_fmt(format_args!("{:?}\0", value)).ok();
        }
    }
}

struct Fnv1a64(u64);

impl Default for Fnv1a64 {
    fn default() -> Self {
        Self(0xcbf29ce484222325)
    }
}

impl Fnv1a64 {
    fn write(&mut self, bytes: &[u8]) {
        self.0 = bytes.iter().fold(self.0, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        });
    }

    fn finish(self) -> u64 {
        self.0
    }
}

impl std::fmt::Write for Fnv1a64 {
    fn write_str(&mut self, value: &str) -> std::fmt::Result {
        self.write(value.as_bytes());
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SourceDescriptor {
    pub agent: AgentKind,
    pub session_id: String,
    pub environment: DiscoveryEnvironment,
    pub source: SessionSource,
    /// The bounded contract selected while discovery still knows the source route.
    pub source_format: SourceFormat,
    /// The discovered agent surface. Do not reconstruct it from a path later.
    pub surface: String,
    pub updated_at_epoch: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceVersion {
    pub fingerprint: String,
    pub estimated_bytes: Option<u64>,
    pub streamability: Streamability,
    pub source_format: SourceFormat,
    pub surface: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Streamability {
    RecordStream,
    DatabaseRows,
    WholeDocumentFallback,
    InlineMaterialized,
}

impl super::Explorers {
    pub async fn source_version(
        &self,
        descriptor: &SourceDescriptor,
        read: Option<&super::SourceRead>,
    ) -> Option<SourceVersion> {
        match &descriptor.source {
            SessionSource::File(_) => {
                let read = read?;
                let stat = read.stat.clone()?;
                let estimated_bytes = Some(stat.size);
                let fingerprint = match descriptor.source_format {
                    SourceFormat::ClineMessagesContractV1
                    | SourceFormat::KiroCliV2Bundle
                    | SourceFormat::KiroCliV3Bundle
                    | SourceFormat::CopilotCliJsonl => {
                        bundle_fingerprint(&descriptor.source, descriptor.source_format)
                            .unwrap_or_else(|| {
                                FingerprintInputs {
                                    stat,
                                    head_hash: read.head_hash,
                                }
                                .fingerprint()
                            })
                    }
                    _ => FingerprintInputs {
                        stat,
                        head_hash: read.head_hash,
                    }
                    .fingerprint(),
                };
                let streamability = if matches!(
                    descriptor.agent,
                    AgentKind::Claude
                        | AgentKind::Codex
                        | AgentKind::Pi
                        | AgentKind::Omp
                        | AgentKind::Copilot
                ) {
                    Streamability::RecordStream
                } else {
                    Streamability::WholeDocumentFallback
                };
                Some(SourceVersion {
                    fingerprint,
                    estimated_bytes,
                    streamability,
                    source_format: descriptor.source_format,
                    surface: descriptor.surface.clone(),
                })
            }
            SessionSource::ProviderDb {
                agent,
                db_path,
                session_id,
                ..
            } => {
                if *agent == AgentKind::OpenCode
                    && !matches!(
                        descriptor.source_format,
                        SourceFormat::OpenCodeSqliteV1 | SourceFormat::OpenCodeSqliteV2
                    )
                {
                    return None;
                }
                let (latest, rows) = self
                    .provider_db_fingerprint(agent, db_path, session_id)
                    .await?;
                Some(SourceVersion {
                    fingerprint: if *agent == AgentKind::Windsurf
                        && descriptor.source_format == SourceFormat::DevinLocalSqlite
                    {
                        devin_provider_db_fingerprint(latest, rows)
                    } else {
                        provider_db_fingerprint(latest, rows)
                    },
                    estimated_bytes: None,
                    streamability: Streamability::DatabaseRows,
                    source_format: descriptor.source_format,
                    surface: descriptor.surface.clone(),
                })
            }
            SessionSource::Inline { content, .. } => Some(SourceVersion {
                fingerprint: inline_source_fingerprint(content),
                estimated_bytes: Some(content.len() as u64),
                streamability: Streamability::InlineMaterialized,
                source_format: descriptor.source_format,
                surface: descriptor.surface.clone(),
            }),
        }
    }
}

pub fn inline_source_fingerprint(content: &str) -> String {
    FingerprintInputs {
        stat: SourceStat {
            identity: None,
            size: content.len() as u64,
            modified_nanos: None,
            changed_nanos: None,
        },
        head_hash: Some(content_hash_of(content.as_bytes())),
    }
    .fingerprint()
}

/// Returns the discovery fingerprint for a file-backed bundle.
pub fn bundle_fingerprint(source: &SessionSource, format: SourceFormat) -> Option<String> {
    let SessionSource::File(path) = source else {
        return None;
    };
    let mut paths = match format {
        SourceFormat::ClineMessagesContractV1 => {
            let root = path
                .ancestors()
                .find(|ancestor| ancestor.file_name().is_some_and(|name| name == ".cline"))?;
            let directory = path.parent()?;
            let session_id = path.file_stem()?.to_str()?;
            let database = root.join("data/db/sessions.db");
            let mut paths = vec![path.clone()];
            if super::native_companion_database_paths(&database).is_ok() {
                paths.push(database.clone());
            }
            paths.push(directory.join(format!("{session_id}.messages.json")));
            if let Ok(connection) = crate::discovery::source_fs::open_database(
                database,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ) && let Ok(mut statement) = connection.prepare(
                "SELECT agent_id, parent_session_id, messages_path FROM sessions WHERE is_subagent = 1",
            ) && let Ok(rows) = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            }) {
                for row in rows.flatten() {
                    let (agent_id, parent_session_id, messages_path) = row;
                    let referenced = Path::new(&messages_path);
                    if parent_session_id.as_deref() == Some(session_id)
                        || referenced.parent() == Some(directory)
                    {
                        paths.push(directory.join(format!("{agent_id}.messages.json")));
                    }
                }
            }
            paths
        }
        SourceFormat::KiroCliV2Bundle => vec![path.clone(), path.with_extension("jsonl")],
        SourceFormat::KiroCliV3Bundle => {
            vec![path.clone(), path.parent()?.join("messages.jsonl")]
        }
        SourceFormat::CopilotCliJsonl if path.file_name()?.to_str()? == "events.jsonl" => {
            let database = path.parent()?.parent()?.join("session-store.db");
            let mut paths = vec![path.clone()];
            if super::native_companion_database_paths(&database).is_ok() {
                paths.push(database);
            }
            paths
        }
        _ => return None,
    };
    paths.sort();
    paths.dedup();
    let parts: Vec<_> = paths
        .iter()
        .map(|path| (path.to_string_lossy().into_owned(), file_fingerprint(path)))
        .collect();
    serde_json::to_string(&parts)
        .ok()
        .map(|value| format!("bundle-v1:{value}"))
}

fn file_fingerprint(path: &Path) -> String {
    let Ok(metadata) = crate::discovery::source_fs::metadata(path) else {
        return "-".to_owned();
    };
    let mtime = metadata
        .modified()
        .ok()
        .and_then(system_time_nanos)
        .unwrap_or_default();
    format!("{mtime}:{}", metadata.len())
}

/// Keep the original public name for Claude callers.
pub use child_file_generation as claude_child_generation;

/// Identify a child transcript by file metadata alone. Call on a blocking worker.
/// Check provider sidecars separately. Return `None` if the file identity or timestamps are unavailable.
pub fn child_file_generation(path: &Path) -> Option<String> {
    #[cfg(unix)]
    let stat = SourceStat::from_unix_metadata(&super::source_fs::listed_file_metadata(path).ok()?);
    #[cfg(not(unix))]
    let stat = SourceStat::from_open_std_file(&super::source_fs::open(path).ok()?)?;
    stat.identity.as_ref()?;
    stat.modified_nanos?;
    stat.changed_nanos?;
    Some(
        FingerprintInputs {
            stat,
            head_hash: None,
        }
        .fingerprint(),
    )
}

/// Identity and time inputs from an open handle or a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceStat {
    pub identity: Option<String>,
    pub size: u64,
    pub modified_nanos: Option<i128>,
    pub changed_nanos: Option<i128>,
}

impl SourceStat {
    /// Identify an open OpenCode database for admission and subsequent reads.
    /// Call this on a blocking worker. macOS can reassign device numbers at boot.
    pub fn opencode_database_identity(file: &std::fs::File) -> Option<String> {
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::fs::MetadataExt;

            let mut attributes = libc::attrlist {
                bitmapcount: libc::ATTR_BIT_MAP_COUNT,
                reserved: 0,
                commonattr: 0,
                volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
                dirattr: 0,
                fileattr: 0,
                forkattr: 0,
            };
            #[repr(C)]
            struct Volume {
                length: u32,
                uuid: [u8; 16],
            }
            let mut volume = Volume {
                length: 0,
                uuid: [0; 16],
            };
            // SAFETY: The file owns the descriptor. The buffer holds the Darwin
            // length field and the single requested fixed-size UUID.
            let result = unsafe {
                libc::fgetattrlist(
                    file.as_raw_fd(),
                    std::ptr::from_mut(&mut attributes).cast(),
                    std::ptr::from_mut(&mut volume).cast(),
                    size_of::<Volume>(),
                    0,
                )
            };
            if result == 0
                && volume.length as usize == size_of::<Volume>()
                && volume.uuid != [0; 16]
            {
                let uuid = uuid::Uuid::from_bytes(volume.uuid);
                let inode = file.metadata().ok()?.ino();
                return Some(format!("mac-volume:{uuid}:{inode}"));
            }
        }
        // Some network filesystems do not supply a volume UUID.
        Self::from_open_std_file(file)?.identity
    }

    pub async fn from_open_file(file: &tokio::fs::File) -> Option<Self> {
        let metadata = file.metadata().await.ok()?;
        Some(Self::from_open_metadata(file, &metadata))
    }

    pub async fn from_path(path: &Path) -> Option<Self> {
        let metadata = crate::discovery::source_fs::asynchronous::metadata(path)
            .await
            .ok()?;
        Some(Self::from_path_metadata(&metadata))
    }

    pub fn from_open_std_file(file: &std::fs::File) -> Option<Self> {
        let metadata = file.metadata().ok()?;
        Some(Self::from_open_std_metadata(file, &metadata))
    }

    #[cfg(unix)]
    fn from_open_metadata(_file: &tokio::fs::File, metadata: &std::fs::Metadata) -> Self {
        Self::from_unix_metadata(metadata)
    }

    #[cfg(windows)]
    fn from_open_metadata(file: &tokio::fs::File, metadata: &std::fs::Metadata) -> Self {
        use std::os::windows::io::AsRawHandle;

        Self::from_windows_handle(file.as_raw_handle(), metadata)
    }

    #[cfg(unix)]
    fn from_open_std_metadata(_file: &std::fs::File, metadata: &std::fs::Metadata) -> Self {
        Self::from_unix_metadata(metadata)
    }

    #[cfg(windows)]
    fn from_open_std_metadata(file: &std::fs::File, metadata: &std::fs::Metadata) -> Self {
        use std::os::windows::io::AsRawHandle;

        Self::from_windows_handle(file.as_raw_handle(), metadata)
    }

    #[cfg(windows)]
    fn from_windows_handle(
        handle: std::os::windows::io::RawHandle,
        metadata: &std::fs::Metadata,
    ) -> Self {
        use std::mem::MaybeUninit;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
            GetFileInformationByHandleEx,
        };

        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
        let mut basic = MaybeUninit::<FILE_BASIC_INFO>::zeroed();
        // SAFETY: the file owns the valid handle, and both output buffers match the requested types.
        let (info_ok, basic_ok) = unsafe {
            (
                GetFileInformationByHandle(handle, info.as_mut_ptr()),
                GetFileInformationByHandleEx(
                    handle,
                    FileBasicInfo,
                    basic.as_mut_ptr().cast(),
                    std::mem::size_of::<FILE_BASIC_INFO>() as u32,
                ),
            )
        };
        let identity = (info_ok != 0).then(|| {
            // SAFETY: GetFileInformationByHandle initialized the buffer after it returned success.
            let info = unsafe { info.assume_init() };
            let file_index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
            format!("{}:{file_index}", info.dwVolumeSerialNumber)
        });
        let changed_nanos = (basic_ok != 0)
            .then(|| {
                // SAFETY: GetFileInformationByHandleEx initialized the buffer after it returned success.
                let basic = unsafe { basic.assume_init() };
                windows_change_time_to_unix_nanos(basic.ChangeTime)
            })
            .flatten();
        Self {
            identity,
            size: metadata.len(),
            modified_nanos: metadata.modified().ok().and_then(system_time_nanos),
            changed_nanos,
        }
    }

    #[cfg(unix)]
    fn from_path_metadata(metadata: &std::fs::Metadata) -> Self {
        Self::from_unix_metadata(metadata)
    }

    #[cfg(windows)]
    fn from_path_metadata(metadata: &std::fs::Metadata) -> Self {
        Self {
            identity: None,
            size: metadata.len(),
            modified_nanos: metadata.modified().ok().and_then(system_time_nanos),
            changed_nanos: None,
        }
    }

    #[cfg(unix)]
    fn from_unix_metadata(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;

        Self {
            identity: Some(format!("{}:{}", metadata.dev(), metadata.ino())),
            size: metadata.len(),
            modified_nanos: metadata.modified().ok().and_then(system_time_nanos),
            changed_nanos: Some(
                i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec()),
            ),
        }
    }
}

/// Fingerprint inputs are separate from the filesystem for deterministic tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FingerprintInputs {
    pub stat: SourceStat,
    pub head_hash: Option<u64>,
}

impl FingerprintInputs {
    /// Decode a file fingerprint or a child generation. Unknown versions and
    /// database fingerprints cannot prove that a file is safe to reuse.
    pub fn parse(stamp: &str) -> Option<Self> {
        fn nanos(value: &str) -> Option<Option<i128>> {
            match value {
                "-" => Some(None),
                _ => value.parse().ok().map(Some),
            }
        }

        // Device and file IDs can contain colons.
        let mut fields = stamp.strip_prefix("sv1:")?.rsplitn(5, ':');
        let head_hash = match fields.next()? {
            "-" => None,
            hash if hash.len() == 16 => Some(u64::from_str_radix(hash, 16).ok()?),
            _ => return None,
        };
        let changed_nanos = nanos(fields.next()?)?;
        let modified_nanos = nanos(fields.next()?)?;
        let size = fields.next()?.parse().ok()?;
        let identity = match fields.next()? {
            "" => return None,
            "-" => None,
            id => Some(id.to_owned()),
        };
        Some(Self {
            stat: SourceStat {
                identity,
                size,
                modified_nanos,
                changed_nanos,
            },
            head_hash,
        })
    }

    pub fn fingerprint(&self) -> String {
        format!(
            "sv1:{}:{}:{}:{}:{}",
            self.stat.identity.as_deref().unwrap_or("-"),
            self.stat.size,
            optional_i128(self.stat.modified_nanos),
            optional_i128(self.stat.changed_nanos),
            self.head_hash
                .map(|hash| format!("{hash:016x}"))
                .unwrap_or_else(|| "-".to_string())
        )
    }
}

pub fn head_hash_of(bytes: &[u8]) -> u64 {
    hash_bytes(bytes.iter().take(FINGERPRINT_HEAD_BYTES))
}

fn content_hash_of(bytes: &[u8]) -> u64 {
    hash_bytes(bytes.iter())
}

fn hash_bytes<'a>(bytes: impl Iterator<Item = &'a u8>) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x100_0000_01b3;

    bytes.fold(OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(PRIME)
    })
}

fn optional_i128(value: Option<i128>) -> String {
    value.map_or_else(|| "-".to_string(), |value| value.to_string())
}

fn system_time_nanos(time: SystemTime) -> Option<i128> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i128::try_from(duration.as_nanos()).ok(),
        Err(error) => i128::try_from(error.duration().as_nanos())
            .ok()
            .map(|nanos| -nanos),
    }
}

#[cfg(windows)]
fn windows_change_time_to_unix_nanos(change_time: i64) -> Option<i128> {
    if change_time == 0 {
        return None;
    }
    Some((i128::from(change_time) - 116_444_736_000_000_000i128) * 100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn fixed_inputs(bytes: &[u8]) -> FingerprintInputs {
        FingerprintInputs {
            stat: SourceStat {
                identity: Some("device:file".to_string()),
                size: 70_001,
                modified_nanos: Some(100),
                changed_nanos: Some(200),
            },
            head_hash: Some(head_hash_of(bytes)),
        }
    }

    #[test]
    fn missing_optional_acp_directories_are_not_partial() {
        let root = TempDir::new().unwrap();
        let missing = root.path().join("acp-messages");

        let (records, partial) = devin_acp_companion_records_in(&[missing], &HashSet::new());

        assert!(records.is_empty());
        assert!(!partial);
    }

    #[cfg(unix)]
    #[test]
    fn denied_acp_directory_symlink_marks_companions_partial() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new().unwrap();
        let target = TempDir::new().unwrap();
        let directory = root.path().join("acp-messages");
        symlink(target.path(), &directory).unwrap();

        let (records, partial) = devin_acp_companion_records_in(&[directory], &HashSet::new());

        assert!(records.is_empty());
        assert!(partial);
    }

    #[cfg(unix)]
    #[test]
    fn skipped_acp_file_symlink_marks_companions_partial() {
        use std::os::unix::fs::symlink;

        let root = TempDir::new().unwrap();
        let directory = root.path().join("acp-messages");
        std::fs::create_dir(&directory).unwrap();
        let target = root.path().join("target.json");
        std::fs::write(&target, b"{}\n").unwrap();
        symlink(target, directory.join("child.json")).unwrap();

        let (records, partial) = devin_acp_companion_records_in(&[directory], &HashSet::new());

        assert!(records.is_empty());
        assert!(partial);
    }

    #[test]
    fn the_head_hash_matches_the_canonical_fnv1a64_vectors() {
        assert_eq!(format!("{:016x}", head_hash_of(b"")), "cbf29ce484222325");
        assert_eq!(format!("{:016x}", head_hash_of(b"a")), "af63dc4c8601ec8c");
        assert_eq!(
            format!("{:016x}", head_hash_of(b"foobar")),
            "85944171f73967e8"
        );
    }

    #[test]
    fn claude_sidecar_fingerprint_bounds_content_reads() {
        let directory = TempDir::new().unwrap();
        let transcript = directory.path().join("agent-child.jsonl");
        let sidecar = transcript.with_extension("meta.json");
        assert_eq!(claude_sidecar_fingerprint(&transcript).unwrap(), "missing");
        let file = std::fs::File::create(&sidecar).unwrap();
        file.set_len(1024 * 1024 * 1024).unwrap();
        let fingerprint = claude_sidecar_fingerprint(&transcript).unwrap();
        assert!(fingerprint.ends_with(&format!(
            ":{:016x}",
            head_hash_of(&vec![0; FINGERPRINT_HEAD_BYTES])
        )));
        std::fs::remove_file(&sidecar).unwrap();
        assert_eq!(claude_sidecar_fingerprint(&transcript).unwrap(), "missing");
    }

    #[test]
    fn a_rewrite_inside_the_head_region_changes_the_head_hash_component() {
        let bytes = vec![b'a'; 70_001];
        let mut rewritten = bytes.clone();
        rewritten[100] = b'b';

        assert_ne!(
            fixed_inputs(&bytes).fingerprint(),
            fixed_inputs(&rewritten).fingerprint()
        );
    }

    #[test]
    fn a_rewrite_below_the_head_region_leaves_the_head_hash_component() {
        let bytes = vec![b'a'; 70_001];
        let mut rewritten = bytes.clone();
        rewritten[70_000] = b'b';

        assert_eq!(
            fixed_inputs(&bytes).fingerprint(),
            fixed_inputs(&rewritten).fingerprint()
        );
    }

    #[test]
    fn an_absent_component_renders_a_placeholder() {
        let inputs = FingerprintInputs {
            stat: SourceStat {
                identity: None,
                size: 12,
                modified_nanos: None,
                changed_nanos: None,
            },
            head_hash: None,
        };

        assert_eq!(inputs.fingerprint(), "sv1:-:12:-:-:-");
        assert_eq!(
            FingerprintInputs::parse(&inputs.fingerprint()),
            Some(inputs)
        );
    }

    #[test]
    fn file_fingerprint_round_trips_child_and_parent_generations() {
        let mut inputs = fixed_inputs(b"file");
        inputs.stat.identity = Some("1:2:3".into());
        inputs.stat.modified_nanos = Some(-12);
        for hash in [Some(0), Some(u64::MAX), None] {
            inputs.head_hash = hash;
            assert_eq!(
                FingerprintInputs::parse(&inputs.fingerprint()).unwrap(),
                inputs
            );
        }
        for invalid in [
            "sv2:id:1:2:3:-",
            "sv1:db:12:3",
            "sv1::1:2:3:-",
            "sv1:id:-1:2:3:-",
            "sv1:id:1:bad:3:-",
            "sv1:id:1:2:3:123",
        ] {
            assert_eq!(FingerprintInputs::parse(invalid), None);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_source_stat_reports_identity_and_change_time() {
        let dir = TempDir::new().expect("tempdir");
        let first_path = dir.path().join("first.jsonl");
        let second_path = dir.path().join("second.jsonl");
        tokio::fs::write(&first_path, b"first")
            .await
            .expect("write first");
        tokio::fs::write(&second_path, b"second")
            .await
            .expect("write second");
        let first_file = tokio::fs::File::open(&first_path)
            .await
            .expect("open first");
        let second_file = tokio::fs::File::open(&second_path)
            .await
            .expect("open second");

        let first = SourceStat::from_open_file(&first_file)
            .await
            .expect("first stat");
        let first_again = SourceStat::from_open_file(&first_file)
            .await
            .expect("second stat");
        let second = SourceStat::from_open_file(&second_file)
            .await
            .expect("other stat");

        assert!(
            first
                .identity
                .as_deref()
                .is_some_and(|value| value.contains(':'))
        );
        assert!(first.changed_nanos.is_some());
        assert_eq!(first, first_again);
        assert_ne!(first.identity, second.identity);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn opencode_identity_tracks_the_open_volume_and_inode_across_replacement() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("opencode.db");
        let original = std::fs::File::create(&path).unwrap();
        let identity = SourceStat::opencode_database_identity(&original).unwrap();
        assert!(identity.starts_with("mac-volume:"));
        std::fs::rename(&path, directory.path().join("old.db")).unwrap();
        let replacement = std::fs::File::create(path).unwrap();
        assert_eq!(
            SourceStat::opencode_database_identity(&original).unwrap(),
            identity
        );
        assert_ne!(
            SourceStat::opencode_database_identity(&replacement).unwrap(),
            identity
        );
    }

    fn descriptor(agent: AgentKind, source: SessionSource) -> SourceDescriptor {
        SourceDescriptor {
            agent,
            session_id: "session-1".to_string(),
            environment: DiscoveryEnvironment::default(),
            source,
            source_format: SourceFormat::Uncharacterized,
            surface: "unknown".to_owned(),
            updated_at_epoch: Some(100),
        }
    }

    #[tokio::test]
    async fn source_version_for_a_file_reports_size_and_record_stream() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("session.jsonl");
        let content = b"{\"session_id\":\"session-1\"}\n";
        tokio::fs::write(&path, content)
            .await
            .expect("write source");
        let log = super::super::SessionLog {
            agent_type: AgentKind::Claude,
            source: SessionSource::File(path),
            updated_at: Some(100),
            environment: DiscoveryEnvironment::default(),
        };
        let read = super::super::session_log_read(&log)
            .await
            .expect("source read");
        let descriptor = descriptor(log.agent_type, log.source);

        let version = super::super::Explorers::DISK
            .source_version(&descriptor, Some(&read))
            .await
            .expect("source version");

        assert_eq!(version.estimated_bytes, Some(content.len() as u64));
        assert_eq!(version.streamability, Streamability::RecordStream);
        assert!(version.fingerprint.starts_with("sv1:"));
    }

    #[tokio::test]
    async fn source_version_for_a_codex_file_reports_a_record_stream() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("rollout.jsonl");
        tokio::fs::write(&path, b"{}\n")
            .await
            .expect("write source");
        let log = super::super::SessionLog {
            agent_type: AgentKind::Codex,
            source: SessionSource::File(path),
            updated_at: Some(100),
            environment: DiscoveryEnvironment::default(),
        };
        let read = super::super::session_log_read(&log)
            .await
            .expect("source read");
        let descriptor = descriptor(log.agent_type, log.source);

        let version = super::super::Explorers::DISK
            .source_version(&descriptor, Some(&read))
            .await
            .expect("source version");

        assert_eq!(version.streamability, Streamability::RecordStream);
    }

    #[tokio::test]
    async fn source_version_is_none_when_the_source_cannot_be_read() {
        let v2_descriptor = descriptor(
            AgentKind::Claude,
            SessionSource::File(std::path::PathBuf::from("/missing/session.jsonl")),
        );

        assert!(
            super::super::Explorers::DISK
                .source_version(&v2_descriptor, None)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn an_inline_source_is_fingerprinted_from_its_content() {
        let content = "synthetic inline session";
        let descriptor = descriptor(
            AgentKind::Claude,
            SessionSource::Inline {
                label: "inline-1".to_string(),
                content: content.to_string(),
                source_format: None,
            },
        );

        let version = super::super::Explorers::DISK
            .source_version(&descriptor, None)
            .await
            .expect("source version");

        assert_eq!(version.estimated_bytes, Some(content.len() as u64));
        assert_eq!(version.streamability, Streamability::InlineMaterialized);
        assert_eq!(
            version.fingerprint,
            format!(
                "sv1:-:{}:-:-:{:016x}",
                content.len(),
                content_hash_of(content.as_bytes())
            )
        );
    }

    #[tokio::test]
    async fn an_inline_rewrite_after_the_file_head_changes_the_fingerprint() {
        let content = "a".repeat(FINGERPRINT_HEAD_BYTES + 1);
        let first = descriptor(
            AgentKind::Claude,
            SessionSource::Inline {
                label: "inline-1".to_string(),
                content: content.clone(),
                source_format: None,
            },
        );
        let mut rewritten = content;
        rewritten.replace_range(FINGERPRINT_HEAD_BYTES.., "b");
        let second = descriptor(
            AgentKind::Claude,
            SessionSource::Inline {
                label: "inline-1".to_string(),
                content: rewritten,
                source_format: None,
            },
        );

        let first = super::super::Explorers::DISK
            .source_version(&first, None)
            .await
            .expect("first version");
        let second = super::super::Explorers::DISK
            .source_version(&second, None)
            .await
            .expect("second version");

        assert_ne!(first.fingerprint, second.fingerprint);
    }

    #[tokio::test]
    async fn a_provider_db_source_reuses_the_provider_fingerprint() {
        let dir = TempDir::new().expect("tempdir");
        let db_path = dir.path().join("opencode.db");
        let connection = rusqlite::Connection::open(&db_path).expect("database");
        connection
            .execute_batch(
                "CREATE TABLE session (
                     id TEXT PRIMARY KEY, parent_id TEXT,
                     time_created INTEGER, time_updated INTEGER);
                 CREATE TABLE message (
                     session_id TEXT, time_created INTEGER, time_updated INTEGER);
                 CREATE TABLE part (
                     session_id TEXT, time_created INTEGER, time_updated INTEGER);
                 INSERT INTO session VALUES ('session-1', NULL, 100, 120);",
            )
            .expect("schema");
        drop(connection);
        let descriptor = descriptor(
            AgentKind::OpenCode,
            SessionSource::ProviderDb {
                agent: AgentKind::OpenCode,
                db_path,
                session_id: "session-1".to_string(),
                source_format: Some(SourceFormat::OpenCodeSqliteV1),
            },
        );
        let descriptor = SourceDescriptor {
            source_format: SourceFormat::OpenCodeSqliteV1,
            ..descriptor
        };

        let version = super::super::Explorers::DISK
            .source_version(&descriptor, None)
            .await
            .expect("source version");

        assert!(version.fingerprint.starts_with("sv1:db:"));
        assert!(version.fingerprint.ends_with(":1"));
        assert_eq!(version.estimated_bytes, None);
        assert_eq!(version.streamability, Streamability::DatabaseRows);
    }

    #[tokio::test]
    async fn true_v2_uses_a_separate_native_database_fingerprint() {
        let dir = TempDir::new().expect("tempdir");
        let db_path = dir.path().join("opencode.db");
        let connection = rusqlite::Connection::open(&db_path).expect("database");
        connection
            .execute_batch(
                r#"CREATE TABLE session_v2 (
                     id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT,
                     time_created INTEGER, time_updated INTEGER, data TEXT
                 );
                 CREATE TABLE session_message (
                     id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                     time_created INTEGER, time_updated INTEGER, data TEXT
                 );
                 CREATE UNIQUE INDEX session_message_session_seq_idx
                     ON session_message(session_id, seq);
                 INSERT INTO session_v2 VALUES
                     ('ses_v2', NULL, '/repo', 'V2', 100, 120, '{}');
                 INSERT INTO session_message VALUES
                     ('msg_v2', 'ses_v2', 'user', 1, 110, 115, '{"text":"hello"}');"#,
            )
            .expect("schema and fixture");
        drop(connection);
        let v2_descriptor = descriptor(
            AgentKind::OpenCode,
            SessionSource::ProviderDb {
                agent: AgentKind::OpenCode,
                db_path,
                session_id: "ses_v2".to_string(),
                source_format: Some(SourceFormat::OpenCodeSqliteV2),
            },
        );
        let v2_descriptor = SourceDescriptor {
            source_format: SourceFormat::OpenCodeSqliteV2,
            ..v2_descriptor
        };

        let version = super::super::Explorers::DISK
            .source_version(&v2_descriptor, None)
            .await
            .expect("V2 source version");
        assert!(version.fingerprint.starts_with("sv1:db:"));
        assert!(version.fingerprint.ends_with(":2"));
        assert_eq!(version.source_format, SourceFormat::OpenCodeSqliteV2);
        assert_eq!(version.streamability, Streamability::DatabaseRows);

        let unknown = descriptor(
            AgentKind::OpenCode,
            SessionSource::ProviderDb {
                agent: AgentKind::OpenCode,
                db_path: std::path::PathBuf::from("/unused/opencode.db"),
                session_id: "session-1".to_string(),
                source_format: None,
            },
        );
        assert!(
            super::super::Explorers::DISK
                .source_version(&unknown, None)
                .await
                .is_none()
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_source_stat_reports_identity_and_change_time() {
        use std::mem::MaybeUninit;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
            GetFileInformationByHandleEx,
        };

        let dir = TempDir::new().expect("tempdir");
        let first_path = dir.path().join("first.jsonl");
        let second_path = dir.path().join("second.jsonl");
        tokio::fs::write(&first_path, b"first")
            .await
            .expect("write first");
        tokio::fs::write(&second_path, b"second")
            .await
            .expect("write second");
        let first_file = tokio::fs::File::open(&first_path)
            .await
            .expect("open first");
        let second_file = tokio::fs::File::open(&second_path)
            .await
            .expect("open second");

        let first = SourceStat::from_open_file(&first_file)
            .await
            .expect("first stat");
        let first_again = SourceStat::from_open_file(&first_file)
            .await
            .expect("second stat");
        let second = SourceStat::from_open_file(&second_file)
            .await
            .expect("other stat");

        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
        let mut basic = MaybeUninit::<FILE_BASIC_INFO>::zeroed();
        // SAFETY: the file owns the valid handle, and both output buffers match the requested types.
        let (info_ok, basic_ok) = unsafe {
            (
                GetFileInformationByHandle(first_file.as_raw_handle(), info.as_mut_ptr()),
                GetFileInformationByHandleEx(
                    first_file.as_raw_handle(),
                    FileBasicInfo,
                    basic.as_mut_ptr().cast(),
                    std::mem::size_of::<FILE_BASIC_INFO>() as u32,
                ),
            )
        };
        assert_ne!(info_ok, 0);
        assert_ne!(basic_ok, 0);
        // SAFETY: both handle queries initialized their output buffers after they returned success.
        let (info, basic) = unsafe { (info.assume_init(), basic.assume_init()) };
        let file_index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        let expected_identity = format!("{}:{file_index}", info.dwVolumeSerialNumber);

        assert_eq!(first.identity.as_deref(), Some(expected_identity.as_str()));
        assert_eq!(
            first.changed_nanos,
            windows_change_time_to_unix_nanos(basic.ChangeTime)
        );
        assert_eq!(first, first_again);
        assert_ne!(first.identity, second.identity);
        assert_eq!(windows_change_time_to_unix_nanos(0), None);
        assert!(windows_change_time_to_unix_nanos(1).is_some_and(|value| value < 0));
    }
}
