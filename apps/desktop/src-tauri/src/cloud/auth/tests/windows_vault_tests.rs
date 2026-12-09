use super::*;
use std::fs;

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
    let vault = WindowsVault::new(profile.path(), service, account);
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
    let reopened = WindowsVault::new(profile.path(), service, account);
    assert_eq!(reopened.read().unwrap().as_deref(), Some(second.as_slice()));
    let encrypted = fs::read(vault.directory.join(&vault.name)).unwrap();
    assert!(
        !encrypted
            .windows(b"refresh_token".len())
            .any(|bytes| bytes == b"refresh_token")
    );
    reopened.write(None).unwrap();
    assert!(vault.read().unwrap().is_none());
    assert!(!vault.directory.join(&vault.name).exists());
}

#[test]
fn profile_namespace_and_tampered_ciphertext_fail_closed() {
    let profile = profile();
    let vault = WindowsVault::new(profile.path(), "desktop-test", "same-account");
    vault.write(Some(b"synthetic proof")).unwrap();

    let wrong_service = WindowsVault::new(profile.path(), "different-service", "same-account");
    assert!(wrong_service.read().unwrap().is_none());
    let path = vault.directory.join(&vault.name);
    let mut encrypted = fs::read(&path).unwrap();
    let directory = PrivateDirectory::open(&wrong_service.directory).unwrap();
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
