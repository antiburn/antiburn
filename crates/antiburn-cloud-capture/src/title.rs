//! Bounded observations of titles stored outside the captured native stream.

use crate::{MetadataEvidence, MetadataObservation, MetadataSection};

/// The map key and schema for the Desktop session title section.
pub const SECTION_KEY: &str = "antiburn.session-title.v1";
const METHOD: &str = "session-title";
const MAX_TITLE_BYTES: usize = 1024;
const MAX_SECTION_BYTES: usize = 4096;

/// Local proof of the Codex home paired with an approved sessions directory.
/// Store it with the approval. It does not change the native upload identity.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct CodexTitleHome {
    device: u64,
    inode: u64,
    created: std::time::SystemTime,
}

/// Return whether this capture format can use an external title observation.
pub fn supports(format: crate::CaptureSourceKind) -> bool {
    use crate::CaptureSourceKind::{CodexJsonl, CursorCliAgentJsonl};
    matches!(format, CodexJsonl | CursorCliAgentJsonl)
}

/// Return the verified data digest for an observation of this native session.
/// Use it as a local selection key. The digest excludes observation time.
pub fn fingerprint<'a>(section: &'a MetadataSection, native_session_id: &str) -> Option<&'a str> {
    let [
        MetadataEvidence::LocalObservation {
            method,
            data_sha256,
            ..
        },
    ] = section.evidence.as_slice()
    else {
        return None;
    };
    let data = section.data.as_object()?;
    if section.schema != SECTION_KEY
        || section.producer.name != "antiburn-desktop"
        || !matches!(section.observation, MetadataObservation::ObservedAt { unix_millis, .. }
            if (1..=253_402_300_799_999).contains(&unix_millis))
        || method != METHOD
        || data.len() != 2
        || data.get("native_session_id")?.as_str()? != native_session_id
        || !match data.get("title")? {
            serde_json::Value::Null => true,
            serde_json::Value::String(title) => !title.is_empty() && title.len() <= MAX_TITLE_BYTES,
            _ => false,
        }
        || serde_json::to_vec(section).ok()?.len() > MAX_SECTION_BYTES
        || crate::contract::digest(&serde_json::to_vec(&section.data).ok()?) != *data_sha256
    {
        return None;
    }
    Some(data_sha256)
}

#[cfg(any(unix, windows))]
mod sources {
    use super::*;
    #[cfg(unix)]
    use crate::filesystem::open_source;
    #[cfg(windows)]
    use crate::windows::open_source;
    use crate::{
        Candidate, Error, Limits, MetadataProducer, Result,
        directory::Directory,
        discovery::CandidateSource,
        header_file::{HeaderFileSource, parse_object},
        opencode::{AdmittedDatabase, check_deadline, sql_error},
    };
    use rusqlite::Connection;
    use serde::Deserialize;
    use serde_json::{Value, json, value::RawValue};
    use std::{
        fs::File,
        io::{BufRead, BufReader, ErrorKind, Read},
        path::Path,
        time::{Duration, Instant},
    };

    const LOOKUP_TIME: Duration = Duration::from_millis(500);
    const MAX_INDEX_BYTES: u64 = 16 * 1024 * 1024;

    impl CodexTitleHome {
        /// Translate a device number between the saved and live bindings for
        /// the same macOS volume. The host must verify the sessions scope.
        /// Title reads still check the live device, inode and birth time.
        #[cfg(target_os = "macos")]
        pub fn map_device(mut self, from: u64, to: u64) -> Self {
            if self.device == from {
                self.device = to;
            }
            self
        }

        /// Bind the approval to the open directory and its creation time.
        fn from_handle(file: &File) -> Result<Self> {
            let metadata = file.metadata()?;
            #[cfg(unix)]
            let (device, inode) = {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            };
            #[cfg(windows)]
            let (device, inode) = crate::windows::queue_file_identity(file)?;
            Ok(Self {
                device,
                inode,
                created: metadata.created()?,
            })
        }

        /// Pin the home that contains the exact `sessions` directory the host
        /// is approving. Call only on a blocking worker under source access.
        pub fn admit(root: &Path, sessions_identity: (u64, u64)) -> Result<Self> {
            let home = codex_home(root)?;
            let file = open_source(home, true)?;
            let directory = Directory::source(home)?;
            directory.verify_identity(&file)?;
            if directory.source_dir("sessions")?.physical_identity()? != sessions_identity {
                return Err(Error::SourceChanged);
            }
            directory.verify_path(home)?;
            Self::from_handle(&file)
        }
    }

    fn codex_home(root: &Path) -> Result<&Path> {
        root.parent()
            .filter(|_| root.ends_with("sessions"))
            .ok_or(Error::InvalidSource)
    }

    impl Candidate {
        /// Read a provider title for the exact source under an authorized root.
        ///
        /// Call on a bounded blocking worker. The host must authorize the
        /// provider root and explicitly allow the companion path. For Codex,
        /// supply the home proof saved with approval for this exact root. A
        /// failed read supplies no section.
        pub fn observe_title(
            &self,
            root: &Path,
            codex_title_home: Option<&CodexTitleHome>,
            limits: &Limits,
            allowed: &dyn Fn(&Path) -> bool,
            producer_version: &str,
            unix_millis: u64,
        ) -> Option<MetadataSection> {
            if !supports(self.source_kind()) {
                return None;
            }
            let store = self.store_identities(root).ok()?;
            let deadline = Instant::now() + LOOKUP_TIME;
            let title = match &self.source {
                CandidateSource::Codex(source, policy) => {
                    let approved_home = codex_title_home?;
                    let (mut file, generation) = source.pin(limits).ok()?;
                    #[cfg(windows)]
                    let _read_pin = crate::windows::pin_source_read(&file).ok()?;
                    crate::codex::read_header(
                        &mut file,
                        &source.native_session_id,
                        policy.map(|policy| (source.path.as_path(), policy)),
                    )
                    .ok()?;
                    let observed = codex_title(root, source, approved_home, allowed, deadline);
                    if !generation.matches(&file).ok()? || generation != source.pin(limits).ok()?.1
                    {
                        return None;
                    }
                    observed
                }
                CandidateSource::Cursor(source) => source.title(limits, allowed, deadline),
                _ => return None,
            }
            .ok()??;
            if self.store_identities(root).ok()? != store || Instant::now() >= deadline {
                return None;
            }
            let data = json!({ "native_session_id": self.native_session_id(), "title": title });
            let data_sha256 = crate::contract::digest(&serde_json::to_vec(&data).ok()?);
            let section = MetadataSection {
                schema: SECTION_KEY.into(),
                producer: MetadataProducer {
                    name: "antiburn-desktop".into(),
                    version: producer_version.into(),
                    unknown_fields: Default::default(),
                },
                observation: MetadataObservation::ObservedAt {
                    unix_millis,
                    unknown_fields: Default::default(),
                },
                evidence: vec![MetadataEvidence::LocalObservation {
                    method: METHOD.into(),
                    data_sha256,
                    unknown_fields: Default::default(),
                }],
                data,
                unknown_fields: Default::default(),
            };
            fingerprint(&section, self.native_session_id())?;
            Some(section)
        }
    }

    fn codex_title(
        root: &Path,
        source: &HeaderFileSource,
        approved_home: &CodexTitleHome,
        allowed: &dyn Fn(&Path) -> bool,
        deadline: Instant,
    ) -> Result<Option<Value>> {
        let home = codex_home(root)?;
        let expected_home = (approved_home.device, approved_home.inode);
        if !allowed(home) || source.source_root_identity(home)? != expected_home {
            return Ok(None);
        }
        let home_file = open_source(home, true)?;
        let directory = Directory::source(home)?;
        directory.verify_identity(&home_file)?;
        if CodexTitleHome::from_handle(&home_file)? != *approved_home {
            return Err(Error::SourceChanged);
        }
        let state = home.join("state_5.sqlite");
        if !database_allowed(&state, allowed) {
            return Ok(None);
        }
        match AdmittedDatabase::open(&state) {
            Ok(database) => {
                let opened_home = database.ancestor_handle(home)?;
                if CodexTitleHome::from_handle(opened_home)? != *approved_home {
                    return Err(Error::SourceChanged);
                }
                let connection = database.connect(deadline)?;
                let title =
                    codex_thread_name(&connection, &source.native_session_id, &source.path)?;
                database.verify(Some(&connection))?;
                if !database_allowed(&state, allowed) || !allowed(home) {
                    return Ok(None);
                }
                if let Some(title) = title {
                    return Ok(Some(Value::String(title)));
                }
            }
            Err(Error::Io(ErrorKind::NotFound)) => {}
            Err(error) => return Err(error),
        }
        let index = home.join("session_index.jsonl");
        if !allowed(&index) {
            return Ok(None);
        }
        let title = codex_index_title(&directory, &source.native_session_id, deadline)?;
        directory.verify_path(home)?;
        Ok(title.filter(|_| allowed(&index) && allowed(home)))
    }

    fn codex_thread_name(conn: &Connection, id: &str, rollout: &Path) -> Result<Option<String>> {
        require_table(conn, "threads")?;
        // The writer also puts prompt text in `title`. Only the dedicated name
        // column proves a stored name independently of the rollout prompts.
        let mut statement = conn
            .prepare(
                "SELECT CASE WHEN octet_length(rollout_path) <= 4096 THEN rollout_path END,
                        CASE WHEN name IS NULL OR (typeof(name) = 'text' AND octet_length(name) <= 1024)
                             THEN name ELSE 0 END
                   FROM threads WHERE id COLLATE BINARY = ?1 LIMIT 2",
            )
            .map_err(sql_error)?;
        let mut rows = statement.query([id]).map_err(sql_error)?;
        let Some(row) = rows.next().map_err(sql_error)? else {
            return Ok(None);
        };
        let path: String = row.get(0).map_err(sql_error)?;
        let name: Option<String> = row.get(1).map_err(sql_error)?;
        if rows.next().map_err(sql_error)?.is_some()
            || path.as_str() != rollout.to_str().ok_or(Error::InvalidSource)?
        {
            return Err(Error::InvalidSource);
        }
        Ok(name.filter(|name| !name.trim().is_empty()))
    }

    fn codex_index_title(
        directory: &Directory,
        id: &str,
        deadline: Instant,
    ) -> Result<Option<Value>> {
        #[derive(Deserialize)]
        struct IndexedTitle<'a> {
            id: String,
            thread_name: String,
            #[serde(borrow)]
            updated_at: Option<&'a RawValue>,
        }
        use crate::filesystem::FileGeneration;
        const FILENAME: &str = "session_index.jsonl";

        let file = directory.source_file(FILENAME)?;
        #[cfg(windows)]
        let _read_pin = crate::windows::pin_source_read(&file)?;
        let generation = FileGeneration::read(&file)?;
        if generation.len() > MAX_INDEX_BYTES {
            return Err(Error::Limit);
        }
        let mut reader = BufReader::new(&file).take(generation.len());
        let mut bytes = Vec::new();
        let mut last = None;
        loop {
            check_deadline(deadline)?;
            bytes.clear();
            if (&mut reader)
                .take(crate::METADATA_BYTES + 1)
                .read_until(b'\n', &mut bytes)?
                == 0
            {
                break;
            }
            if bytes.len() as u64 > crate::METADATA_BYTES || bytes.last() != Some(&b'\n') {
                return Err(Error::InvalidSource);
            }
            let text = std::str::from_utf8(&bytes).map_err(|_| Error::InvalidSource)?;
            let record: IndexedTitle<'_> = parse_object(text).ok_or(Error::InvalidSource)?;
            if record.id == id
                && record
                    .updated_at
                    .and_then(|timestamp| serde_json::from_str::<String>(timestamp.get()).ok())
                    .is_some_and(|timestamp| crate::activity::parse_timestamp(&timestamp).is_some())
            {
                last = if record.thread_name.is_empty() {
                    // Codex appends the empty string when a name patch clears it.
                    Some(Value::Null)
                } else {
                    title_value(Value::String(record.thread_name))
                };
            }
        }
        if !generation.matches(&file)? || !generation.matches(&directory.source_file(FILENAME)?)? {
            return Err(Error::SourceChanged);
        }
        Ok(last)
    }

    pub(crate) fn cursor_store_title(
        path: &Path,
        id: &str,
        expected_directory: &Directory,
        deadline: Instant,
    ) -> Result<Option<Value>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ChatTitle {
            agent_id: String,
            name: Value,
        }

        let database = AdmittedDatabase::open(path)?;
        let directory = database.ancestor_handle(path.parent().ok_or(Error::InvalidSource)?)?;
        expected_directory.verify_identity(directory)?;
        let connection = database.connect(deadline)?;
        require_table(&connection, "meta")?;
        let mut query = connection.prepare(
            "SELECT CASE WHEN typeof(value) = 'text' AND octet_length(value) <= 65536 THEN value END
               FROM meta WHERE key COLLATE BINARY = 'sessionMeta' LIMIT 2",
        ).map_err(sql_error)?;
        let mut rows = query.query([]).map_err(sql_error)?;
        let Some(row) = rows.next().map_err(sql_error)? else {
            return Ok(None);
        };
        let raw: String = row.get(0).map_err(sql_error)?;
        if rows.next().map_err(sql_error)?.is_some() {
            return Err(Error::InvalidSource);
        }
        let text = if raw.trim_start().starts_with('{') {
            raw
        } else {
            let mut pairs = raw.as_bytes().chunks_exact(2);
            if !pairs.remainder().is_empty() || !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(Error::InvalidSource);
            }
            let bytes: Option<Vec<u8>> = pairs
                .by_ref()
                .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
                .collect();
            String::from_utf8(bytes.ok_or(Error::InvalidSource)?)
                .map_err(|_| Error::InvalidSource)?
        };
        let record: ChatTitle = parse_object(&text).ok_or(Error::InvalidSource)?;
        if record.agent_id != id {
            return Err(Error::IdentityMismatch);
        }
        database.verify(Some(&connection))?;
        Ok(title_value(record.name))
    }

    /// Check the database and all SQLite sidecars, including files SQLite can create later.
    pub fn database_allowed(path: &Path, allowed: &dyn Fn(&Path) -> bool) -> bool {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        allowed(path)
            && ["-wal", "-shm", "-journal"]
                .into_iter()
                .all(|suffix| allowed(&path.with_file_name(format!("{name}{suffix}"))))
    }

    fn title_value(value: Value) -> Option<Value> {
        match &value {
            Value::Null => Some(value),
            Value::String(title) if !title.trim().is_empty() && title.len() <= MAX_TITLE_BYTES => {
                Some(value)
            }
            _ => None,
        }
    }

    fn require_table(conn: &Connection, name: &str) -> Result<()> {
        let actual: bool = conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_list
                            WHERE schema = 'main' AND name = ?1 AND type = 'table')",
                [name],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        if actual {
            Ok(())
        } else {
            Err(Error::UnsupportedSource)
        }
    }
}

#[cfg(any(unix, windows))]
pub(crate) use sources::cursor_store_title;
#[cfg(any(unix, windows))]
pub use sources::database_allowed;
