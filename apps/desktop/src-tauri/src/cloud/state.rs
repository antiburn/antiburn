//! Durable authentication markers. The controller mutex serializes operations;
//! the lifetime owner lock excludes other processes from the same vault namespace.
//! Synchronous file operations require admitted blocking work.

use super::auth::{Failure, KeyringVault, Vault, random};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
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

/// One owner serializes all local grants for this application profile.
pub struct StateStore {
    profile: PathBuf,
    legacy_service: Option<String>,
    owner: Mutex<Option<Arc<File>>>,
}

impl StateStore {
    /// Defer filesystem access until a blocking worker needs the profile.
    pub fn new(profile: &Path) -> Self {
        Self {
            profile: profile.to_owned(),
            legacy_service: None,
            owner: Mutex::default(),
        }
    }

    /// Only the installed app can retire entries under its keyring service name.
    pub fn with_legacy_service(mut self, service: String) -> Self {
        self.legacy_service = Some(service);
        self
    }

    /// Keep the stable owner lock for the lifetime of the controller.
    pub fn lock(&self) -> Result<Guard, Failure> {
        let mut owner = self.owner.lock().map_err(|_| Failure::Unavailable)?;
        let cloud = self.profile.join("cloud");
        let directory = cloud.join("auth");
        if owner.is_none() {
            private_directory(&cloud)?;
            private_directory(&directory)?;
            let file = private_options()
                .read(true)
                .write(true)
                .create(true)
                .open(directory.join("owner.lock"))
                .map_err(|_| Failure::CredentialFailed)?;
            verify_file(&file)?;
            file.try_lock().map_err(|_| Failure::Unavailable)?;
            sync_directory(&directory)?;
            if let Some(service) = &self.legacy_service {
                retire_legacy(&self.profile, service)?;
            }
            *owner = Some(Arc::new(file));
        }
        Ok(Guard {
            directory,
            _owner: owner.as_ref().ok_or(Failure::Unavailable)?.clone(),
        })
    }
}

/// Exclude a running prelaunch build before touching its known files and keyring slots.
/// Keep an empty, closed marker for retry if the keyring is locked.
fn retire_legacy(profile: &Path, service: &str) -> Result<(), Failure> {
    let lock_path = profile.join("cloud-auth-owner-v2.lock");
    let lock = match private_options().read(true).write(true).open(&lock_path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(Failure::CredentialFailed),
    };
    verify_file(&lock)?;
    lock.try_lock().map_err(|_| Failure::Unavailable)?;
    let mut complete = true;
    for entry in fs::read_dir(profile).map_err(|_| Failure::CredentialFailed)? {
        let path = entry.map_err(|_| Failure::CredentialFailed)?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let slot = if name == "cloud-auth-state-v2" {
            profile
        } else if name
            .strip_prefix("cloud-auth-state-v2-")
            .is_some_and(|suffix| {
                suffix.len() == 43
                    && URL_SAFE_NO_PAD
                        .decode(suffix)
                        .is_ok_and(|bytes| bytes.len() == 32)
            })
        {
            &path
        } else if name == "cloud-remote-logout-unconfirmed" {
            let file = private_options()
                .read(true)
                .open(&path)
                .map_err(|_| Failure::CredentialFailed)?;
            verify_file(&file)?;
            fs::remove_file(path).map_err(|_| Failure::CredentialFailed)?;
            continue;
        } else {
            continue;
        };
        let marker = private_options()
            .write(true)
            .open(&path)
            .map_err(|_| Failure::CredentialFailed)?;
        verify_file(&marker)?;
        marker
            .set_len(0)
            .and_then(|()| marker.sync_all())
            .map_err(|_| Failure::CredentialFailed)?;
        if KeyringVault::legacy(service.into(), slot)
            .write(None)
            .is_ok()
        {
            fs::remove_file(path).map_err(|_| Failure::CredentialFailed)?;
        } else {
            complete = false;
        }
    }
    if complete {
        fs::remove_file(lock_path).map_err(|_| Failure::CredentialFailed)?;
    }
    sync_directory(profile)
}

/// Do not follow links or share auth directories with another user.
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
    directory: PathBuf,
    _owner: Arc<File>,
}

/// Apply private creation permissions and reject Unix symlink traversal.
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
    /// Read only the current bounded, credential-free state format.
    pub fn read(&mut self) -> Result<Record, Failure> {
        self.read_record(false)
    }

    /// Allow explicit sign-out to replace damaged JSON, but never a future format or an unsafe file.
    pub fn read_for_sign_out(&mut self) -> Result<Record, Failure> {
        self.read_record(true)
    }

    fn read_record(&self, closing: bool) -> Result<Record, Failure> {
        let file = match private_options()
            .read(true)
            .open(self.directory.join("state.json"))
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Record::default());
            }
            Err(_) => return Err(Failure::CredentialFailed),
        };
        verify_file(&file)?;
        let mut bytes = Vec::new();
        file.take(4097)
            .read_to_end(&mut bytes)
            .map_err(|_| Failure::CredentialFailed)?;
        if bytes.len() > 4096 {
            return Err(Failure::CredentialFailed);
        }
        let parsed: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) if closing => return Ok(Record::default()),
            Err(_) => return Err(Failure::CredentialFailed),
        };
        if parsed
            .get("version")
            .is_some_and(|version| version.as_u64() != Some(1))
        {
            return Err(Failure::CredentialFailed);
        }
        let record = match serde_json::from_value(parsed) {
            Ok(record) => record,
            Err(_) if closing => Record::default(),
            Err(_) => return Err(Failure::CredentialFailed),
        };
        Ok(record)
    }

    /// Flush a private replacement before rename and directory sync. A failure
    /// must leave the engine closed; it cannot establish successful credential cleanup.
    pub fn write(&mut self, value: &Record) -> Result<(), Failure> {
        let bytes = serde_json::to_vec(value).map_err(|_| Failure::CredentialFailed)?;
        let temporary = self
            .directory
            .join(format!(".cloud-auth-state-{}.tmp", random()?));
        let result = (|| {
            let mut file = private_options()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|_| Failure::CredentialFailed)?;
            file.write_all(&bytes)
                .and_then(|()| file.sync_all())
                .map_err(|_| Failure::CredentialFailed)?;
            fs::rename(&temporary, self.directory.join("state.json"))
                .map_err(|_| Failure::CredentialFailed)?;
            sync_directory(&self.directory)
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
