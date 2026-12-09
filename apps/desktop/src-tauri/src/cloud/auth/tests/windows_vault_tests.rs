use super::*;
use std::{fs, io::Write};

fn profile() -> tempfile::TempDir {
    let profile = tempfile::tempdir().unwrap();
    fs::create_dir_all(profile.path().join("cloud").join("auth")).unwrap();
    profile
}

#[test]
fn rotates_two_maximum_refresh_proofs_and_removes_the_file() {
    let profile = profile();
    let service = "ai.antiburn.desktop.test";
    let account = "cloud-grant-synthetic";
    let state = StateStore::new(profile.path());
    let vault = WindowsVault::new(state.clone(), service, account);
    let directory = profile.path().join("cloud/auth/credentials");
    let first = serde_json::to_vec(&serde_json::json!({
        "refresh_token": "a".repeat(16_384),
        "replacement": { "refresh_token": "b".repeat(16_384) },
    }))
    .unwrap();
    let second = serde_json::to_vec(&serde_json::json!({
        "refresh_token": "\\".repeat(16_384),
        "replacement": { "refresh_token": "\"".repeat(16_384) },
    }))
    .unwrap();

    assert!(vault.read().unwrap().is_none());
    vault.write(Some(&first)).unwrap();
    assert_eq!(vault.read().unwrap().as_deref(), Some(first.as_slice()));
    vault.write(Some(&second)).unwrap();
    let reopened = WindowsVault::new(state, service, account);
    assert_eq!(reopened.read().unwrap().as_deref(), Some(second.as_slice()));
    let encrypted = fs::read(directory.join(&vault.name)).unwrap();
    assert!(
        !encrypted
            .windows(b"refresh_token".len())
            .any(|bytes| bytes == b"refresh_token")
    );
    reopened.write(None).unwrap();
    assert!(vault.read().unwrap().is_none());
    assert!(!directory.join(&vault.name).exists());
}

#[test]
fn profile_namespace_and_tampered_ciphertext_fail_closed() {
    let profile = profile();
    let state = StateStore::new(profile.path());
    let vault = WindowsVault::new(state.clone(), "desktop-test", "same-account");
    vault.write(Some(b"synthetic proof")).unwrap();

    let wrong_service = WindowsVault::new(state.clone(), "different-service", "same-account");
    assert!(wrong_service.read().unwrap().is_none());
    let path = profile
        .path()
        .join("cloud/auth/credentials")
        .join(&vault.name);
    let mut encrypted = fs::read(&path).unwrap();
    let directory = state.lock().unwrap().credentials().unwrap();
    directory
        .file(&wrong_service.name, true)
        .unwrap()
        .write_all(&encrypted)
        .unwrap();
    assert!(matches!(
        wrong_service.read(),
        Err(Failure::CredentialFailed)
    ));

    let index = encrypted.len() / 2;
    encrypted[index] ^= 1;
    fs::write(&path, encrypted).unwrap();
    assert!(matches!(vault.read(), Err(Failure::CredentialFailed)));
}

#[test]
fn migrated_legacy_proof_cannot_restore_a_deleted_dpapi_file() {
    use super::super::{KeyringVault, Vault};

    struct Cleanup<'a>(&'a KeyringVault);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = self.0.write_keyring(None);
        }
    }

    let profile = profile();
    let state = StateStore::new(profile.path());
    let vault = KeyringVault::new(
        "ai.antiburn.desktop.synthetic-migration".into(),
        profile.path(),
        None,
        state,
    );
    let _cleanup = Cleanup(&vault);
    let origin = "https://api.example";
    let legacy = serde_json::json!({
        "version": 1,
        "generation": "synthetic-generation",
        "issuer": origin,
        "resource": origin,
        "refresh_token": "synthetic-refresh-proof",
        "session": {
            "user": { "id": "synthetic-user", "display_name": "Synthetic account" },
            "grant_id": "synthetic-grant",
            "device_name": "Synthetic desktop",
            "workspace": { "id": "synthetic-workspace", "name": "Personal", "kind": "personal" },
            "resource": origin, "scope": "capture:write", "iss": origin,
            "expires_at": 10000, "access_expires_at": 160,
        },
    });
    vault.write_keyring(Some(&legacy.to_string())).unwrap();

    let directory = vault.windows.state.lock().unwrap().credentials().unwrap();
    let blocked = directory.private_child(&vault.windows.temporary).unwrap();
    assert!(matches!(vault.read(), Err(Failure::CredentialFailed)));
    assert!(vault.windows.legacy_allowed().unwrap());
    assert!(vault.read_keyring().unwrap().is_some());
    drop(blocked);
    drop(directory);
    fs::remove_dir(
        profile
            .path()
            .join("cloud/auth/credentials")
            .join(&vault.windows.temporary),
    )
    .unwrap();

    let migrated = vault.read().unwrap().unwrap();
    assert_eq!(migrated.refresh_token, "synthetic-refresh-proof");
    assert!(vault.read_keyring().unwrap().is_none());

    vault.windows.write(None).unwrap();
    vault.write_keyring(Some(&legacy.to_string())).unwrap();
    assert!(vault.read().unwrap().is_none());
}

#[test]
fn old_marker_retries_cleanup_until_retirement_succeeds() {
    let profile = profile();
    let state = StateStore::new(profile.path());
    let vault = WindowsVault::new(state.clone(), "desktop-test", "same-account");
    let directory = state.lock().unwrap().credentials().unwrap();
    save_marker(&directory, &vault.legacy_marker).unwrap();
    assert!(!vault.legacy_allowed().unwrap());

    assert!(matches!(
        vault.retire_legacy(|| Err(Failure::CredentialFailed)),
        Err(Failure::CredentialFailed)
    ));
    assert!(!marker_exists(&directory, &vault.legacy_retired_marker).unwrap());
    let mut deleted = false;
    vault
        .retire_legacy(|| {
            deleted = true;
            Ok(())
        })
        .unwrap();
    assert!(deleted);
    let reopened = WindowsVault::new(state, "desktop-test", "same-account");
    reopened
        .retire_legacy(|| panic!("retired entry must not access the keyring"))
        .unwrap();
}
