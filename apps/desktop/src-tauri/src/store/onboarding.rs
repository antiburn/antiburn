use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::Store;

const PROMOTION_COMPLETED_AT_KEY: &str = "internal:promotionOnboardingCompletedAt";
const PROMOTION_SEEN_KEY: &str = "internal:promotionSeenV1";
const RETIRED_PROMOTIONS_KEY: &str = "internal:retiredPromotionsV1";
const PROMOTION_DELAY_SECONDS: i64 = 24 * 60 * 60;

/// Local onboarding and promotion history used to select an announcement.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromotionReadiness {
    pub manual: bool,
    pub automatic: bool,
    pub seen_promotions: BTreeSet<String>,
    pub retired_promotions: BTreeSet<String>,
}

const ONBOARDING_STATE_KEY: &str = "internal:desktopOnboardingState";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OnboardingState {
    #[default]
    Welcome,
    Sessions,
    Limits,
    Hud,
    Checks,
    Cloud,
    CloudUnavailable,
    Completed,
}

/// The desktop process owns one progress record per profile. Store clones and
/// read-only views share the same snapshot. It never grants upload permission.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Progress {
    state: OnboardingState,
    completed_at: Option<i64>,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl Progress {
    fn save(&mut self, state: OnboardingState) -> Result<()> {
        let next = Self {
            state,
            completed_at: (state == OnboardingState::Completed)
                .then(|| time::OffsetDateTime::now_utc().unix_timestamp()),
            path: self.path.clone(),
        };
        if let Some(path) = &next.path {
            let directory = path
                .parent()
                .ok_or_else(|| anyhow::anyhow!("missing profile directory"))?;
            let mut file = tempfile::NamedTempFile::new_in(directory)?;
            serde_json::to_writer(&mut file, &next)?;
            file.as_file().sync_all()?;
            file.persist(path)?;
        }
        *self = next;
        Ok(())
    }
}

impl Store {
    /// Read older installs once before scans start. A later save replaces the
    /// screen and completion time together without waiting for a SQLite writer.
    pub(super) fn load_onboarding_progress(&self) -> Result<()> {
        let connection = self.lock();
        let path = connection
            .path()
            .filter(|p| !p.is_empty())
            .map(|_| super::database_path(self.state_dir()).with_extension("onboarding.json"));
        let saved = match path.as_ref().map(std::fs::File::open).transpose() {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                tracing::warn!(event = "onboarding_progress_read_failed", io_kind = ?error.kind());
                let mut progress = self.onboarding.lock().unwrap_or_else(|e| e.into_inner());
                progress.path = path;
                return Ok(());
            }
        };
        let mut progress = if let Some(file) = saved {
            use std::io::Read;
            serde_json::from_reader::<_, Progress>(file.take(4096)).unwrap_or_else(|_| {
                tracing::warn!(event = "onboarding_progress_invalid");
                Progress::default()
            })
        } else {
            let stored: Option<String> = connection
                .query_row(
                    "SELECT value FROM setting WHERE key = ?1",
                    [PROMOTION_COMPLETED_AT_KEY],
                    |row| row.get(0),
                )
                .optional()?;
            Progress {
                state: read_onboarding_state(&connection)?,
                completed_at: stored.map(|value| value.parse().unwrap_or(-1)),
                path: None,
            }
        };
        progress.path = path;
        *self.onboarding.lock().unwrap_or_else(|e| e.into_inner()) = progress;
        Ok(())
    }

    pub fn onboarding_state(&self) -> Result<OnboardingState> {
        Ok(self
            .onboarding
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state)
    }

    /// Clear only onboarding progress for a development replay.
    #[cfg(debug_assertions)]
    pub(crate) fn reset_onboarding(&self) -> Result<()> {
        anyhow::ensure!(self.onboarding_writable, "read-only onboarding state");
        self.onboarding
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .save(OnboardingState::Welcome)
    }

    /// Read onboarding eligibility and committed promotion history together.
    pub(crate) fn promotion_readiness(
        &self,
        later_session: bool,
        now: i64,
    ) -> Result<PromotionReadiness> {
        let progress = self.onboarding.lock().unwrap_or_else(|e| e.into_inner());
        let manual = progress.state == OnboardingState::Completed;
        let delay_elapsed = progress.completed_at.is_none_or(|completed_at| {
            completed_at >= 0 && now.saturating_sub(completed_at) >= PROMOTION_DELAY_SECONDS
        });
        drop(progress);
        let connection = self.lock();
        Ok(PromotionReadiness {
            manual,
            automatic: manual && later_session && delay_elapsed,
            seen_promotions: read_promotion_ids(&connection, PROMOTION_SEEN_KEY)?,
            retired_promotions: read_promotion_ids(&connection, RETIRED_PROMOTIONS_KEY)?,
        })
    }

    /// Commit seen promotion revisions without losing pairs from earlier writes.
    pub(crate) fn mark_promotions_seen(&self, keys: Vec<String>) -> Result<()> {
        anyhow::ensure!(
            keys.iter().all(|key| valid_promotion_key(key)),
            "invalid promotion key"
        );
        let mut connection = self.lock();
        let transaction = connection.transaction()?;
        let mut seen = read_promotion_ids(&transaction, PROMOTION_SEEN_KEY)?;
        let count = seen.len();
        seen.extend(keys);
        if seen.len() != count {
            transaction.execute(
                "INSERT INTO setting (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![PROMOTION_SEEN_KEY, serde_json::to_string(&seen)?],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Retire one campaign across revisions. Return whether this call saved a new retirement.
    pub(crate) fn retire_promotion(&self, id: String) -> Result<bool> {
        anyhow::ensure!(valid_promotion_id(&id), "invalid promotion id");
        let mut connection = self.lock();
        let transaction = connection.transaction()?;
        let mut retired = read_promotion_ids(&transaction, RETIRED_PROMOTIONS_KEY)?;
        let added = retired.insert(id);
        if added {
            transaction.execute(
                "INSERT INTO setting (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![RETIRED_PROMOTIONS_KEY, serde_json::to_string(&retired)?],
            )?;
        }
        transaction.commit()?;
        Ok(added)
    }

    /// Save the current screen. Completion stays final if a draft arrives late.
    pub fn set_onboarding_state(
        &self,
        requested: OnboardingState,
    ) -> Result<(OnboardingState, OnboardingState)> {
        anyhow::ensure!(self.onboarding_writable, "read-only onboarding state");
        let mut progress = self.onboarding.lock().unwrap_or_else(|e| e.into_inner());
        let previous = progress.state;
        if previous == OnboardingState::Completed || previous == requested {
            return Ok((previous, previous));
        }
        progress.save(requested)?;
        Ok((previous, requested))
    }
}

fn read_promotion_ids(connection: &Connection, key: &str) -> Result<BTreeSet<String>> {
    let stored = connection
        .query_row("SELECT value FROM setting WHERE key = ?1", [key], |row| {
            row.get::<_, String>(0)
        })
        .optional()?;
    match stored {
        Some(value) => Ok(serde_json::from_str(&value)?),
        None => Ok(BTreeSet::new()),
    }
}

fn valid_promotion_key(key: &str) -> bool {
    let Some((id, revision)) = key.split_once('@') else {
        return false;
    };
    valid_promotion_id(id)
        && !revision.starts_with('0')
        && revision.bytes().all(|byte| byte.is_ascii_digit())
        && revision
            .parse::<u64>()
            .is_ok_and(|value| (1..=9_007_199_254_740_991).contains(&value))
}

fn valid_promotion_id(id: &str) -> bool {
    id.split('-').all(|word| {
        !word.is_empty()
            && word
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
}

fn read_onboarding_state(connection: &Connection) -> Result<OnboardingState> {
    let stored = connection
        .query_row(
            "SELECT value FROM setting WHERE key = ?1",
            [ONBOARDING_STATE_KEY],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(stored
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default())
}

#[cfg(test)]
#[path = "tests/promotion_history_integration_tests.rs"]
mod promotion_history_integration_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promotion_delay_requires_completion_time_and_later_app_session() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        assert!(!store.promotion_readiness(true, i64::MAX).unwrap().manual);
        store
            .set_onboarding_state(OnboardingState::Completed)
            .unwrap();
        let completed_at = store.onboarding.lock().unwrap().completed_at.unwrap();
        assert!(
            store
                .promotion_readiness(false, completed_at)
                .unwrap()
                .manual
        );
        assert!(
            !store
                .promotion_readiness(false, completed_at + PROMOTION_DELAY_SECONDS * 2)
                .unwrap()
                .automatic
        );
        assert!(
            !store
                .promotion_readiness(true, completed_at + PROMOTION_DELAY_SECONDS - 1)
                .unwrap()
                .automatic
        );
        assert!(
            !store
                .promotion_readiness(true, completed_at - 1)
                .unwrap()
                .automatic
        );
        drop(store);
        let store = Store::open(directory.path()).unwrap();
        assert!(
            store
                .promotion_readiness(true, completed_at + PROMOTION_DELAY_SECONDS)
                .unwrap()
                .automatic
        );
        store
            .set_onboarding_state(OnboardingState::Completed)
            .unwrap();
        assert!(
            store
                .promotion_readiness(true, completed_at + PROMOTION_DELAY_SECONDS)
                .unwrap()
                .automatic
        );
    }

    #[test]
    fn earlier_install_preserves_completion_and_promotion_delay() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        store
            .set_internal_values_checked(&[
                (ONBOARDING_STATE_KEY, "\"completed\""),
                (PROMOTION_COMPLETED_AT_KEY, "invalid"),
            ])
            .unwrap();
        drop(store);
        let store = Store::open(directory.path()).unwrap();
        assert_eq!(
            store.onboarding_state().unwrap(),
            OnboardingState::Completed
        );
        assert!(!store.promotion_readiness(true, i64::MAX).unwrap().automatic);
        store
            .lock()
            .execute(
                "DELETE FROM setting WHERE key = ?1",
                [PROMOTION_COMPLETED_AT_KEY],
            )
            .unwrap();
        drop(store);
        let store = Store::open(directory.path()).unwrap();
        assert!(store.promotion_readiness(true, 0).unwrap().automatic);
    }

    #[test]
    #[cfg(debug_assertions)]
    fn debug_reset_preserves_other_settings_and_allows_replay() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(directory.path()).unwrap();
        store
            .lock()
            .execute(
                "INSERT INTO setting (key, value) VALUES ('test:preserved', 'saved')",
                [],
            )
            .unwrap();
        store
            .set_onboarding_state(OnboardingState::Completed)
            .unwrap();
        store.reset_onboarding().unwrap();
        assert_eq!(store.onboarding_state().unwrap(), OnboardingState::Welcome);
        assert!(!store.promotion_readiness(true, i64::MAX).unwrap().automatic);
        store
            .set_onboarding_state(OnboardingState::Completed)
            .unwrap();
        assert!(
            !store
                .promotion_readiness(true, time::OffsetDateTime::now_utc().unix_timestamp())
                .unwrap()
                .automatic
        );
        store.reset_onboarding().unwrap();
        let preserved: String = store
            .lock()
            .query_row(
                "SELECT value FROM setting WHERE key = 'test:preserved'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(preserved, "saved");
        store
            .set_onboarding_state(OnboardingState::Sessions)
            .unwrap();
        assert_eq!(store.onboarding_state().unwrap(), OnboardingState::Sessions);
        store.reset_onboarding().unwrap();
        assert_eq!(store.onboarding_state().unwrap(), OnboardingState::Welcome);
    }

    #[test]
    fn onboarding_draft_survives_reopen_and_settings_writes() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.onboarding_state().unwrap(), OnboardingState::Welcome);
        let mut settings = store.settings().unwrap();
        settings.live_usage_enabled = false;
        settings.analytics_enabled = false;
        settings.cloud_upload_enabled = true;
        settings.sidebar_usage_pins = Some(vec![]);
        store.save_settings(&settings).unwrap();
        store
            .set_onboarding_state(OnboardingState::CloudUnavailable)
            .unwrap();
        drop(store);

        let store = Store::open(directory.path()).unwrap();
        assert_eq!(
            store.onboarding_state().unwrap(),
            OnboardingState::CloudUnavailable
        );
        settings.launch_at_login = false;
        store
            .replace_settings_preserving_interface_scale(&settings, |_, _, _| Ok(()))
            .unwrap();
        assert_eq!(
            store
                .set_onboarding_state(OnboardingState::Completed)
                .unwrap(),
            (
                OnboardingState::CloudUnavailable,
                OnboardingState::Completed
            )
        );
        assert_eq!(store.settings().unwrap(), settings);
    }

    #[test]
    fn onboarding_completion_stays_final_after_reopen_and_late_draft_write() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        store.set_onboarding_state(OnboardingState::Cloud).unwrap();
        store
            .set_onboarding_state(OnboardingState::Completed)
            .unwrap();
        drop(store);

        let store = Store::open(directory.path()).unwrap();
        assert_eq!(
            store.onboarding_state().unwrap(),
            OnboardingState::Completed
        );
        for requested in [OnboardingState::Checks, OnboardingState::Completed] {
            assert_eq!(
                store.set_onboarding_state(requested).unwrap(),
                (OnboardingState::Completed, OnboardingState::Completed)
            );
        }
        assert!(!store.settings().unwrap().cloud_upload_enabled);
        assert!(store.settings().unwrap().live_usage_active());
    }

    #[test]
    fn onboarding_unknown_draft_falls_back_to_welcome_without_legacy_flag() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        store
            .set_internal_values_checked(&[
                ("onboardingCompleted", "true"),
                (ONBOARDING_STATE_KEY, "\"unknown\""),
            ])
            .unwrap();
        drop(store);
        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.onboarding_state().unwrap(), OnboardingState::Welcome);
    }

    #[test]
    fn damaged_progress_can_be_replaced_without_restoring_legacy_completion() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        store
            .set_internal_values_checked(&[(ONBOARDING_STATE_KEY, "\"completed\"")])
            .unwrap();
        let path = store.onboarding.lock().unwrap().path.clone().unwrap();
        drop(store);
        for invalid in ["{", r#"{"state":"unknown"}"#] {
            std::fs::write(&path, invalid).unwrap();
            let store = Store::open(directory.path()).unwrap();
            assert_eq!(store.onboarding_state().unwrap(), OnboardingState::Welcome);
            store.set_onboarding_state(OnboardingState::Cloud).unwrap();
            drop(store);
            assert_eq!(
                Store::open(directory.path())
                    .unwrap()
                    .onboarding_state()
                    .unwrap(),
                OnboardingState::Cloud
            );
        }
    }
}
