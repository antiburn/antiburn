//! Retire only known prelaunch files and vault slots under both profile locks.
use super::*;
use crate::store::Store;

type Erase = dyn Fn(&Path) -> Result<(), Failure> + Send + Sync;
pub(super) struct LegacyVault {
    store: Store,
    erase: Box<Erase>,
}
impl LegacyVault {
    pub(super) fn new(
        store: Store,
        erase: impl Fn(&Path) -> Result<(), Failure> + Send + Sync + 'static,
    ) -> Self {
        Self {
            store,
            erase: Box::new(erase),
        }
    }

    fn retire_rows(&self, profile: &Path, next_rowid: &mut Option<i64>) -> anyhow::Result<bool> {
        const BATCH_SIZE: usize = 16;
        let rows = {
            let db = self.store.lock();
            let exists:bool=db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='cloud_workspace_slot')",
                [], |row|row.get(0),
            )?;
            if !exists {
                return Ok(true);
            }
            let mut query = db.prepare(
                "SELECT rowid, issuer, resource, account_id, workspace_id
                FROM cloud_workspace_slot WHERE rowid >= ?1 ORDER BY rowid LIMIT ?2",
            )?;
            query
                .query_map(
                    rusqlite::params![next_rowid.unwrap_or(i64::MIN), BATCH_SIZE],
                    |row| {
                        let id = row.get::<_, i64>(0)?;
                        let binding = [1, 2, 3, 4].map(|column| row.get::<_, String>(column));
                        Ok((id, binding))
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        // Wrap after a short batch. Advance past failures so one locked slot cannot
        // keep later rows out of every batch during this profile owner's lifetime.
        *next_rowid = if rows.len() == BATCH_SIZE {
            rows.last().and_then(|(id, _)| id.checked_add(1))
        } else {
            None
        };
        for (id, columns) in rows {
            let [Ok(issuer), Ok(resource), Ok(account), Ok(workspace)] = columns else {
                // Keep unreadable metadata for retry without discarding the rest of the batch.
                continue;
            };
            let binding = [issuer, resource, account, workspace];
            let namespace = URL_SAFE_NO_PAD.encode(Sha256::digest(serde_json::to_vec(&binding)?));
            if (self.erase)(&profile.join(format!("cloud-auth-state-v2-{namespace}"))).is_ok() {
                self.store
                    .lock()
                    .execute("DELETE FROM cloud_workspace_slot WHERE rowid=?1", [id])?;
            }
        }
        let db = self.store.lock();
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cloud_workspace_slot)",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(false);
        }
        db.execute("DROP TABLE cloud_workspace_slot", [])?;
        Ok(true)
    }
}

#[derive(Default)]
pub(super) struct Retirement {
    profile: Scan,
    auth: Scan,
    personal_done: bool,
    rows_done: bool,
    next_rowid: Option<i64>,
}
#[derive(Default)]
struct Scan {
    entries: Option<fs::ReadDir>,
    retry: bool,
    done: bool,
}
impl Scan {
    fn advance(&mut self, directory: &Path, mut retire: impl FnMut(&Path) -> Result<(), Failure>) {
        if self.done {
            return;
        }
        if self.entries.is_none() {
            self.entries = fs::read_dir(directory).ok();
        }
        let Some(entries) = self.entries.as_mut() else {
            return;
        };
        for _ in 0..32 {
            match entries.next() {
                Some(Ok(entry)) => self.retry |= retire(&entry.path()).is_err(),
                Some(Err(_)) => self.retry = true,
                None => {
                    self.done = !self.retry;
                    self.retry = false;
                    self.entries = None;
                    break;
                }
            }
        }
    }
}
fn digest_name(s: &str) -> bool {
    s.len() == 43 && URL_SAFE_NO_PAD.decode(s).is_ok_and(|b| b.len() == 32)
}
fn temporary(name: &str) -> bool {
    name.strip_prefix(".cloud-auth-state-")
        .and_then(|s| s.strip_suffix(".tmp"))
        .is_some_and(digest_name)
}
/// Invalidate the old marker even if its vault is locked. Leave the name for retry.
fn close_marker(path: &Path) -> Result<(), Failure> {
    if !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) {
        return Err(Failure::CredentialFailed);
    }
    let file = private_options()
        .write(true)
        .open(path)
        .map_err(|_| Failure::CredentialFailed)?;
    verify_file(&file)?;
    file.set_len(0)
        .and_then(|()| file.sync_all())
        .map_err(|_| Failure::CredentialFailed)
}
fn remove_private(path: &Path) -> Result<(), Failure> {
    let meta = fs::symlink_metadata(path).map_err(|_| Failure::CredentialFailed)?;
    if !meta.is_file() {
        return Ok(());
    }
    let file = private_options()
        .read(true)
        .open(path)
        .map_err(|_| Failure::CredentialFailed)?;
    verify_file(&file)?;
    fs::remove_file(path).map_err(|_| Failure::CredentialFailed)?;
    sync_directory(path.parent().ok_or(Failure::CredentialFailed)?)
}
impl Retirement {
    pub(super) fn advance(
        &mut self,
        profile: &Path,
        directory: &Path,
        vault: Option<&LegacyVault>,
    ) {
        self.auth.advance(directory, |path| {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(temporary)
            {
                remove_private(path)
            } else {
                Ok(())
            }
        });
        let Some(vault) = vault else {
            return;
        };
        if !self.personal_done {
            self.personal_done = (vault.erase)(profile).is_ok();
        }
        if !self.rows_done {
            self.rows_done = vault
                .retire_rows(profile, &mut self.next_rowid)
                .unwrap_or(false);
        }
        self.profile.advance(profile, |path| {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return Ok(());
            };
            if name == "cloud-auth-state-v2" {
                close_marker(path)?;
                if !self.personal_done {
                    return Err(Failure::CredentialFailed);
                }
            } else if name
                .strip_prefix("cloud-auth-state-v2-")
                .is_some_and(digest_name)
            {
                close_marker(path)?;
                (vault.erase)(path)?;
            } else if name != "cloud-remote-logout-unconfirmed" && !temporary(name) {
                return Ok(());
            }
            remove_private(path)
        });
    }
}
