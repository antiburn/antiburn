//! Windows directory operations for the capture library.

use super::*;
use crate::directory::{EntryKind, SourceDirectoryEntry};
use crate::{Error, Result};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::mem::offset_of;
use windows_sys::Win32::{
    Foundation::ERROR_NO_MORE_FILES,
    Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ID_BOTH_DIR_INFO, FileIdBothDirectoryInfo,
        FileIdBothDirectoryRestartInfo, ReOpenFile,
    },
};

/// Keep one open directory. Private operations also validate each child.
#[derive(Debug)]
pub(crate) enum Directory {
    Source(File),
    Spool(PrivateDirectory),
}

impl Directory {
    /// Admit an authorized directory without imposing private-spool ACLs.
    pub(crate) fn source(path: &Path) -> Result<Self> {
        Ok(Self::Source(open_source(path, true)?))
    }

    /// Require the workspace locator and its SQLite parent to be the same directory.
    pub(crate) fn verify_identity(&self, other: &File) -> Result<()> {
        if !other.metadata()?.is_dir() || !same_file(self.handle(), other)? {
            return Err(Error::SourceChanged);
        }
        Ok(())
    }

    /// Reopen the named root without following reparse points and compare its full file ID.
    pub(crate) fn verify_path(&self, path: &Path) -> Result<()> {
        self.verify_identity(&open_source(path, true)?)
    }

    /// Hash the full volume and file IDs into the queue's existing two-word binding.
    pub(crate) fn physical_identity(&self) -> Result<(u64, u64)> {
        let (volume, file_id) = file_identity(self.handle().as_raw_handle())?;
        let mut digest = Sha256::new();
        digest.update(volume.to_le_bytes());
        digest.update(file_id);
        let digest = digest.finalize();
        let first = u64::from_le_bytes(digest[..8].try_into().expect("SHA-256 has 32 bytes"));
        let second = u64::from_le_bytes(digest[8..16].try_into().expect("SHA-256 has 32 bytes"));
        Ok((first, second))
    }

    /// Open a child without following reparses.
    pub(crate) fn source_dir(&self, name: &str) -> Result<Self> {
        Ok(Self::Source(self.open_child(
            name,
            Some(true),
            GENERIC_READ,
        )?))
    }

    /// Open a regular file without following reparses.
    pub(crate) fn source_file(&self, name: &str) -> Result<File> {
        self.open_child(name, Some(false), GENERIC_READ)
    }

    /// Classify a child without following reparses.
    pub(crate) fn kind(&self, name: &str) -> Result<EntryKind> {
        let file = self.open_child(name, None, FILE_READ_ATTRIBUTES)?;
        Ok(entry_kind(file.metadata()?.file_attributes()))
    }

    fn open_child(&self, name: &str, directory: Option<bool>, access: u32) -> Result<File> {
        let name = component(OsStr::new(name))?;
        Ok(open_relative(
            self.handle(),
            &name,
            directory,
            access,
            FILE_OPEN,
            null_mut(),
        )?)
    }

    /// Create or validate the private spool root.
    pub(crate) fn open(path: &Path) -> Result<Self> {
        Ok(Self::Spool(PrivateDirectory::open(path)?))
    }

    /// Create or reopen a private child without changing its ACL.
    pub(crate) fn create_dir(&self, name: &str) -> Result<Self> {
        Ok(Self::Spool(PrivateDirectory::open_relative(
            &self.private()?.file,
            OsStr::new(name),
            true,
        )?))
    }

    /// Reopen an existing private child without changing its ACL.
    pub(crate) fn open_dir(&self, name: &str) -> Result<Self> {
        Ok(Self::Spool(PrivateDirectory::open_relative(
            &self.private()?.file,
            OsStr::new(name),
            false,
        )?))
    }

    /// Reopen or exclusively create a private single-link file.
    pub(crate) fn file(&self, name: &str, create: bool) -> Result<File> {
        Ok(self.private()?.file(name, create)?)
    }

    /// Append only when the existing record proves it is this interrupted write.
    pub(crate) fn finish_record_write(&self, expected: &[u8], prefix_bytes: usize) -> Result<bool> {
        let mut file = private_open(
            &self.private()?.file,
            OsStr::new("record.next"),
            false,
            GENERIC_WRITE,
            FILE_OPEN,
            false,
            SHARE_ALL,
        )?;
        let mut written = Vec::new();
        (&mut file)
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut written)?;
        if written.len() < prefix_bytes || !expected.starts_with(&written) {
            return Ok(false);
        }
        file.write_all(&expected[written.len()..])?;
        file.sync_all()?;
        drop(file);
        self.rename("record.next", "record.json")?;
        Ok(true)
    }

    /// Open the queue owner by name without allowing Windows to unlink it.
    pub(crate) fn owner_file(&self) -> Result<File> {
        Ok(self.private()?.owner_file("queue.lock")?)
    }

    /// Use the pinned directory for publication. Only records can replace a name.
    pub(crate) fn rename(&self, from: &str, to: &str) -> Result<()> {
        let private = self.private()?;
        if from == "record.next" && to == "record.json" {
            private.replace(from, to)?;
        } else {
            private.rename(from, to, true, false)?;
        }
        Ok(())
    }

    /// Unlink the checked object. Do not remove directory contents here.
    pub(crate) fn remove(&self, name: &str, directory: bool) -> Result<()> {
        Ok(self.private()?.remove(name, directory)?)
    }

    /// Windows flushes file data before publication. Cleanup may replay after a crash.
    pub(crate) fn sync(&self) -> Result<()> {
        self.private()?;
        Ok(())
    }

    pub(in crate::windows) fn handle(&self) -> &File {
        match self {
            Self::Source(file) | Self::Spool(PrivateDirectory { file, .. }) => file,
        }
    }

    fn private(&self) -> Result<&PrivateDirectory> {
        match self {
            Self::Spool(private) => Ok(private),
            Self::Source(_) => Err(Error::InvalidSource),
        }
    }

    /// Open a separate directory enumeration cursor on this exact object.
    pub(crate) fn entries(&self) -> Result<Entries> {
        // SAFETY: the handle is live. A successful call returns a new File object
        // with its own directory enumeration position.
        let handle = unsafe {
            ReOpenFile(
                self.handle().as_raw_handle(),
                GENERIC_READ,
                SHARE_ALL,
                FILE_FLAG_BACKUP_SEMANTICS,
            )
        };
        if handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Entries {
            file: unsafe { File::from_raw_handle(handle) },
            buffer: [0; 2048],
            next: None,
            started: false,
            finished: false,
        })
    }

    pub(crate) fn source_names_bounded(
        &self,
        maximum: usize,
        allow_truncated: bool,
    ) -> Result<Vec<OsString>> {
        let mut entries = self.entries()?;
        let mut names = Vec::new();
        while !allow_truncated || names.len() < maximum {
            let Some(entry) = entries.next_entry()? else {
                break;
            };
            if names.len() >= maximum {
                return Err(Error::Limit);
            }
            names.push(entry.name);
        }
        Ok(names)
    }

    /// Read the full file ID and the last-write and metadata-change times.
    pub(crate) fn generation(&self) -> Result<(u64, [u8; 16], i64, i64)> {
        let handle = self.handle().as_raw_handle();
        let (volume, id) = file_identity(handle)?;
        let info = basic_file_info(handle)?;
        Ok((volume, id, info.LastWriteTime, info.ChangeTime))
    }
}

fn entry_kind(attributes: u32) -> EntryKind {
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        EntryKind::Other
    } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        EntryKind::Directory
    } else {
        EntryKind::File
    }
}

/// Own the enumeration state and one bounded, aligned Windows output buffer.
pub(crate) struct Entries {
    file: File,
    buffer: [u64; 2048],
    next: Option<usize>,
    started: bool,
    finished: bool,
}

impl Entries {
    /// Return one name and metadata hint from the pinned directory handle.
    pub(crate) fn next_entry(&mut self) -> io::Result<Option<SourceDirectoryEntry>> {
        while !self.finished {
            let offset = match self.next {
                Some(offset) => offset,
                None => {
                    if !self.read_batch()? {
                        return Ok(None);
                    }
                    0
                }
            };
            let name_offset = offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
            let buffer_len = size_of_val(&self.buffer);
            if offset % align_of::<FILE_ID_BOTH_DIR_INFO>() != 0
                || offset > buffer_len - name_offset
            {
                return Err(invalid_path());
            }
            // SAFETY: FileIdBothDirectoryInfo returns native aligned records.
            // Read the fields individually because the name varies in length.
            let entry_ptr = unsafe {
                self.buffer
                    .as_ptr()
                    .cast::<u8>()
                    .add(offset)
                    .cast::<FILE_ID_BOTH_DIR_INFO>()
            };
            let (next, attributes, name_bytes) = unsafe {
                (
                    (*entry_ptr).NextEntryOffset as usize,
                    (*entry_ptr).FileAttributes,
                    (*entry_ptr).FileNameLength as usize,
                )
            };
            let remaining = buffer_len - offset;
            if name_bytes == 0
                || !name_bytes.is_multiple_of(2)
                || name_bytes > remaining - name_offset
                || (next != 0 && !(name_offset + name_bytes..remaining).contains(&next))
            {
                return Err(invalid_path());
            }
            self.next = (next != 0).then_some(offset + next);
            let name = unsafe {
                std::slice::from_raw_parts(
                    entry_ptr.cast::<u8>().add(name_offset).cast::<u16>(),
                    name_bytes / 2,
                )
            };
            if !matches!(name, [46] | [46, 46]) {
                return Ok(Some(SourceDirectoryEntry {
                    name: OsString::from_wide(name),
                    kind: Ok(entry_kind(attributes)),
                }));
            }
        }
        Ok(None)
    }

    fn read_batch(&mut self) -> io::Result<bool> {
        let class = if self.started {
            FileIdBothDirectoryInfo
        } else {
            FileIdBothDirectoryRestartInfo
        };
        self.started = true;
        // SAFETY: the buffer is aligned and large enough for a maximum-length directory entry.
        let success = unsafe {
            GetFileInformationByHandleEx(
                self.file.as_raw_handle(),
                class,
                self.buffer.as_mut_ptr().cast(),
                size_of_val(&self.buffer) as u32,
            )
        };
        if success == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
                return Err(error);
            }
            self.finished = true;
            return Ok(false);
        }
        Ok(true)
    }
}
