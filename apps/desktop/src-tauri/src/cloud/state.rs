//! Durable authentication markers. The controller mutex serializes operations;
//! the lifetime owner lock excludes other processes from the same vault namespace.
//! Synchronous file operations require admitted blocking work.

use super::auth::{Failure, random};
#[cfg(windows)]
use antiburn_cloud_capture::windows::PrivateDirectory;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
#[cfg(not(windows))]
use std::fs::{self, OpenOptions};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Durable auth lifecycle. Closed phases cannot restore credentials as active access.
#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    SignedOut,
    Pending,
    Active,
    ReauthRequired,
}

/// Credential-free local state. Only the committed generation can restore a grant.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub version: u8,
    #[serde(rename = "generation")]
    pub epoch: String,
    #[serde(rename = "state")]
    pub phase: Phase,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            version: 1,
            epoch: String::new(),
            phase: Phase::SignedOut,
        }
    }
}

impl Record {
    /// Bind a new closed generation to the exact epoch it superseded. A restart
    /// can identify its leftover keyring entry without storing account or grant data here.
    pub(super) fn closed(&self) -> Result<Self, Failure> {
        let epoch = if self.epoch.is_empty() {
            random()?
        } else if self.phase == Phase::SignedOut {
            self.epoch.clone()
        } else {
            Self::closed_epoch(&self.epoch)
        };
        Ok(Self {
            epoch,
            ..Self::default()
        })
    }

    fn closed_epoch(epoch: &str) -> String {
        format!(
            "closed-{}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(epoch.as_bytes()))
        )
    }

    pub(super) fn closes(&self, epoch: &str) -> bool {
        self.phase == Phase::SignedOut && self.epoch == Self::closed_epoch(epoch)
    }
}

/// Check for ambiguous keys before deciding whether sign-out may repair a record.
struct StateFields {
    values: BTreeMap<String, Box<RawValue>>,
    has_duplicate: bool,
}

impl<'de> Deserialize<'de> for StateFields {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> de::Visitor<'de> for Object {
            type Value = StateFields;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an auth state object")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<StateFields, A::Error> {
                let mut values = BTreeMap::new();
                let mut has_duplicate = false;
                while let Some((key, value)) = map.next_entry()? {
                    has_duplicate |= values.insert(key, value).is_some();
                }
                Ok(StateFields {
                    values,
                    has_duplicate,
                })
            }
        }
        deserializer.deserialize_map(Object)
    }
}

/// One owner serializes all local grants for this application profile.
#[derive(Clone)]
pub struct StateStore {
    profile: PathBuf,
    owner: Arc<Mutex<Option<Arc<Owner>>>>,
}

struct Owner {
    #[cfg(not(windows))]
    directory: PathBuf,
    #[cfg(windows)]
    directory: PrivateDirectory,
    _lock: File,
}

impl StateStore {
    pub fn new(profile: &Path) -> Self {
        Self {
            profile: profile.to_owned(),
            owner: Arc::default(),
        }
    }

    pub fn lock(&self) -> Result<Guard, Failure> {
        let mut owner = self.owner.lock().map_err(|_| Failure::Unavailable)?;
        let guard = match &*owner {
            Some(owner) => Arc::clone(owner),
            None => {
                let guard = Arc::new(Owner::open(&self.profile)?);
                *owner = Some(Arc::clone(&guard));
                guard
            }
        };
        Ok(Guard { owner: guard })
    }
}

impl Owner {
    fn open(profile: &Path) -> Result<Self, Failure> {
        #[cfg(windows)]
        {
            let directory =
                PrivateDirectory::open_auth(profile).map_err(|_| Failure::CredentialFailed)?;
            let lock = directory
                .owner_file("owner.lock")
                .map_err(|_| Failure::CredentialFailed)?;
            lock.try_lock().map_err(|_| Failure::Unavailable)?;
            Ok(Self {
                directory,
                _lock: lock,
            })
        }
        #[cfg(not(windows))]
        {
            let cloud = profile.join("cloud");
            let directory = cloud.join("auth");
            private_directory(&cloud)?;
            private_directory(&directory)?;
            let lock = lock_file(&directory.join("owner.lock"))?;
            Ok(Self {
                directory,
                _lock: lock,
            })
        }
    }
}

#[cfg(not(windows))]
fn lock_file(path: &Path) -> Result<File, Failure> {
    let file = private_options()
        .read(true)
        .write(true)
        .create(true)
        .open(path)
        .map_err(|_| Failure::CredentialFailed)?;
    verify_file(&file)?;
    file.try_lock().map_err(|_| Failure::Unavailable)?;
    sync_directory(path.parent().ok_or(Failure::CredentialFailed)?)?;
    Ok(file)
}

/// Do not follow links or share auth directories with another user.
#[cfg(not(windows))]
fn private_directory(path: &Path) -> Result<(), Failure> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => sync_directory(path.parent().ok_or(Failure::CredentialFailed)?)?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(_) => return Err(Failure::CredentialFailed),
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| Failure::CredentialFailed)?;
    if !metadata.is_dir() {
        return Err(Failure::CredentialFailed);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(Failure::CredentialFailed);
        }
    }
    Ok(())
}

/// Hold the profile lock while reading or replacing the committed generation.
pub struct Guard {
    owner: Arc<Owner>,
}

/// Apply private creation permissions and reject Unix symlink traversal.
#[cfg(not(windows))]
fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options
}

/// Reject nonprivate, foreign-owned, linked, or nonregular state/lock files on Unix.
#[cfg(not(windows))]
fn verify_file(file: &File) -> Result<(), Failure> {
    let metadata = file.metadata().map_err(|_| Failure::CredentialFailed)?;
    if !metadata.is_file() {
        return Err(Failure::CredentialFailed);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err(Failure::CredentialFailed);
        }
    }
    Ok(())
}

/// Flush Unix directory entries after lock creation or atomic state replacement.
#[cfg(not(windows))]
fn sync_directory(directory: &Path) -> Result<(), Failure> {
    #[cfg(unix)]
    File::open(directory)
        .and_then(|file| file.sync_all())
        .map_err(|_| Failure::CredentialFailed)?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

impl Guard {
    /// Admit the credential directory under the same pinned auth owner.
    #[cfg(windows)]
    pub(super) fn credentials(&self) -> Result<PrivateDirectory, Failure> {
        self.owner
            .directory
            .private_child("credentials")
            .map_err(|_| Failure::CredentialFailed)
    }

    /// Read only the current bounded, credential-free state format.
    pub fn read(&mut self) -> Result<Record, Failure> {
        self.read_record(false)
    }

    /// Allow explicit sign-out to replace damaged JSON, but never a future format or an unsafe file.
    pub fn read_for_sign_out(&mut self) -> Result<Record, Failure> {
        self.read_record(true)
    }

    fn read_record(&self, closing: bool) -> Result<Record, Failure> {
        let Some(bytes) = self.read_bytes("state.json")? else {
            return Ok(Record::default());
        };
        let parsed: StateFields = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) if closing => return Ok(Record::default()),
            Err(_) => return Err(Failure::CredentialFailed),
        };
        if parsed.has_duplicate
            || parsed
                .values
                .get("version")
                .is_some_and(|version| serde_json::from_str::<u8>(version.get()).ok() != Some(1))
        {
            return Err(Failure::CredentialFailed);
        }
        match serde_json::from_slice(&bytes) {
            Ok(record) => Ok(record),
            Err(_) if closing => Ok(Record::default()),
            Err(_) => Err(Failure::CredentialFailed),
        }
    }

    /// Retry metadata cannot grant access or change the committed generation.
    pub(super) fn read_retry(&self) -> Result<Option<Vec<u8>>, Failure> {
        self.read_bytes("retry.json")
    }

    /// Keep the retry schedule separate so older clients can still read state.json.
    pub(super) fn write_retry(&self, bytes: &[u8]) -> Result<(), Failure> {
        self.write_bytes("retry.tmp", "retry.json", bytes)
    }

    fn read_bytes(&self, name: &str) -> Result<Option<Vec<u8>>, Failure> {
        #[cfg(windows)]
        let file = self.owner.directory.file(name, false);
        #[cfg(not(windows))]
        let file = private_options()
            .read(true)
            .open(self.owner.directory.join(name));
        let file = match file {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(_) => return Err(Failure::CredentialFailed),
        };
        #[cfg(not(windows))]
        verify_file(&file)?;
        let mut bytes = Vec::new();
        file.take(4097)
            .read_to_end(&mut bytes)
            .map_err(|_| Failure::CredentialFailed)?;
        if bytes.len() > 4096 {
            return Err(Failure::CredentialFailed);
        }
        Ok(Some(bytes))
    }

    /// Flush a private replacement before rename and directory sync. A failure
    /// must leave the engine closed; it cannot establish successful credential cleanup.
    pub fn write(&mut self, value: &Record) -> Result<(), Failure> {
        let bytes = serde_json::to_vec(value).map_err(|_| Failure::CredentialFailed)?;
        self.write_bytes("state.tmp", "state.json", &bytes)
    }

    #[cfg(windows)]
    fn write_bytes(&self, temporary: &str, name: &str, bytes: &[u8]) -> Result<(), Failure> {
        replace_private_file(&self.owner.directory, temporary, name, bytes)
            .map_err(|_| Failure::CredentialFailed)
    }

    #[cfg(not(windows))]
    fn write_bytes(&self, temporary: &str, name: &str, bytes: &[u8]) -> Result<(), Failure> {
        let directory = &self.owner.directory;
        let temporary = directory.join(temporary);
        // The owner lock excludes other writers. Discard any uncommitted write.
        match fs::remove_file(&temporary) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(Failure::CredentialFailed),
        }
        let result = (|| {
            let mut file = private_options()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|_| Failure::CredentialFailed)?;
            file.write_all(bytes)
                .and_then(|()| file.sync_all())
                .map_err(|_| Failure::CredentialFailed)?;
            drop(file);
            fs::rename(&temporary, directory.join(name)).map_err(|_| Failure::CredentialFailed)?;
            sync_directory(directory)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    /// Persist a fresh epoch for a lifecycle boundary before returning it to the engine.
    pub fn replace(&mut self, phase: Phase) -> Result<Record, Failure> {
        let value = Record {
            epoch: random()?,
            phase,
            version: 1,
        };
        self.write(&value)?;
        Ok(value)
    }
}

/// Flush a replacement under the auth owner lock before replacing the live file.
/// On failure, keep the live file and discard the temporary file if possible.
#[cfg(windows)]
pub(super) fn replace_private_file(
    directory: &PrivateDirectory,
    temporary: &str,
    name: &str,
    bytes: &[u8],
) -> std::io::Result<()> {
    remove_private_file(directory, temporary)?;
    let result = (|| {
        let mut file = directory.file(temporary, true)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        directory.replace(temporary, name)
    })();
    if result.is_err() {
        let _ = remove_private_file(directory, temporary);
    }
    result
}

/// Remove a private auth file if it exists. The caller holds the auth owner lock.
#[cfg(windows)]
pub(super) fn remove_private_file(directory: &PrivateDirectory, name: &str) -> std::io::Result<()> {
    match directory.remove_file(name) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
