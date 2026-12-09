//! Store Windows refresh proofs with user-bound DPAPI.

use super::super::state::StateStore;
use super::Failure;
use antiburn_cloud_capture::windows::PrivateDirectory;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

const MAX_CREDENTIAL_BYTES: usize = 256 * 1024;
const MAX_ENCRYPTED_BYTES: usize = MAX_CREDENTIAL_BYTES + 4096;

/// Use the profile owner lock while reading, rotating, or deleting a proof.
pub(super) struct WindowsVault {
    state: StateStore,
    entropy: [u8; 32],
    name: String,
    temporary: String,
    legacy_marker: String,
    legacy_retired_marker: String,
}

impl WindowsVault {
    /// Bind the protected file to the same profile and origins as the prior keyring entry.
    pub(super) fn new(state: StateStore, service: &str, account: &str) -> Self {
        let mut entropy = Sha256::new();
        entropy.update(b"antiburn-cloud-dpapi-v1\0");
        entropy.update(service.as_bytes());
        entropy.update([0]);
        entropy.update(account.as_bytes());
        let entropy: [u8; 32] = entropy.finalize().into();
        let name = URL_SAFE_NO_PAD.encode(entropy);
        Self {
            state,
            entropy,
            name: format!("{name}.dpapi"),
            temporary: format!("{name}.next"),
            legacy_marker: format!("{name}.legacy-disabled"),
            legacy_retired_marker: format!("{name}.legacy-retired"),
        }
    }

    /// A durable marker prevents another legacy lookup after migration or
    /// sign-out, even if the encrypted credential file is missing.
    pub(super) fn legacy_allowed(&self) -> Result<bool, Failure> {
        let directory = self.state.lock()?.credentials()?;
        Ok(!marker_exists(&directory, &self.legacy_marker)?
            && !marker_exists(&directory, &self.legacy_retired_marker)?)
    }

    /// Close lookup before cleanup. The old marker cannot prove cleanup
    /// finished, so only the new marker permits skipping the keyring.
    pub(super) fn retire_legacy(
        &self,
        delete_keyring_entry: impl FnOnce() -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let directory = self.state.lock()?.credentials()?;
        if !marker_exists(&directory, &self.legacy_retired_marker)? {
            save_marker(&directory, &self.legacy_marker)?;
            delete_keyring_entry()?;
            save_marker(&directory, &self.legacy_retired_marker)?;
        }
        Ok(())
    }

    /// Missing proof permits legacy lookup. Failed ACL or decryption checks do not.
    pub(super) fn read(&self) -> Result<Option<Vec<u8>>, Failure> {
        let directory = self.state.lock()?.credentials()?;
        let file = match directory.file(&self.name, false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(storage_failure(error)),
        };
        let mut encrypted = Vec::new();
        file.take(MAX_ENCRYPTED_BYTES as u64 + 1)
            .read_to_end(&mut encrypted)
            .map_err(storage_failure)?;
        if encrypted.is_empty() || encrypted.len() > MAX_ENCRYPTED_BYTES {
            return Err(Failure::CredentialFailed);
        }
        Ok(Some(self.transform(&encrypted, false)?))
    }

    /// Protect before touching disk. A failed replacement keeps the prior proof.
    pub(super) fn write(&self, proof: Option<&[u8]>) -> Result<(), Failure> {
        let encrypted = match proof {
            Some(proof) if proof.len() <= MAX_CREDENTIAL_BYTES => {
                Some(self.transform(proof, true)?)
            }
            Some(_) => return Err(Failure::CredentialFailed),
            None => None,
        };
        let directory = self.state.lock()?.credentials()?;
        remove_if_present(&directory, &self.temporary)?;
        let Some(encrypted) = encrypted else {
            return remove_if_present(&directory, &self.name);
        };
        let result = (|| -> io::Result<()> {
            let mut file = directory.file(&self.temporary, true)?;
            file.write_all(&encrypted)?;
            file.sync_all()?;
            drop(file);
            directory.replace(&self.temporary, &self.name)
        })();
        if result.is_err() {
            let _ = remove_if_present(&directory, &self.temporary);
        }
        result.map_err(storage_failure)
    }

    fn transform(&self, bytes: &[u8], encrypt: bool) -> Result<Vec<u8>, Failure> {
        let input = blob(bytes);
        let entropy = blob(&self.entropy);
        let mut output = DpapiOutput(CRYPT_INTEGER_BLOB::default());
        // SAFETY: all buffers remain live for the call. DPAPI allocates the
        // output. Current-user protection is the default without LOCAL_MACHINE.
        let success = unsafe {
            if encrypt {
                CryptProtectData(
                    &input,
                    null(),
                    &entropy,
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output.0,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    null_mut(),
                    &entropy,
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output.0,
                )
            }
        };
        let maximum = if encrypt {
            MAX_ENCRYPTED_BYTES
        } else {
            MAX_CREDENTIAL_BYTES
        };
        let size = output.0.cbData as usize;
        if success == 0 || output.0.pbData.is_null() || size == 0 || size > maximum {
            return Err(Failure::CredentialFailed);
        }
        // SAFETY: DPAPI returned size bytes in its allocation.
        Ok(unsafe { std::slice::from_raw_parts(output.0.pbData, size) }.to_vec())
    }
}

fn marker_exists(directory: &PrivateDirectory, name: &str) -> Result<bool, Failure> {
    match directory.file(name, false) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(storage_failure(error)),
    }
}

fn save_marker(directory: &PrivateDirectory, name: &str) -> Result<(), Failure> {
    match directory.file(name, true) {
        Ok(file) => file.sync_all().map_err(storage_failure),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => directory
            .file(name, false)
            .map(|_| ())
            .map_err(storage_failure),
        Err(error) => Err(storage_failure(error)),
    }
}

fn remove_if_present(directory: &PrivateDirectory, name: &str) -> Result<(), Failure> {
    match directory.remove_file(name) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(storage_failure(error)),
    }
}

fn storage_failure(_: io::Error) -> Failure {
    Failure::CredentialFailed
}

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    }
}

struct DpapiOutput(CRYPT_INTEGER_BLOB);

impl Drop for DpapiOutput {
    fn drop(&mut self) {
        // SAFETY: DPAPI allocates its output with LocalAlloc.
        unsafe { LocalFree(self.0.pbData.cast()) };
    }
}

#[cfg(test)]
#[path = "tests/windows_vault_tests.rs"]
mod tests;
