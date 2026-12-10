use super::*;

#[test]
fn upgraded_store_caps_sessions_and_preserves_provider_usage_retention() {
    const NOW: i64 = 2_000_000_000;
    const DAY: i64 = 86_400;
    for (legacy_value, usage_days) in [
        (Some("30"), Some(30)),
        (Some("90"), Some(90)),
        (Some("-1"), None),
        (None, None),
        (Some("malformed"), None),
        (Some("60"), None),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let original = Store::open(directory.path()).unwrap();
        {
            let connection = original.lock();
            connection
                .execute_batch("DROP TABLE opencode_legacy_database_key; DROP INDEX opencode_v2_selection_native_id;")
                .unwrap();
            connection.pragma_update(None, "user_version", 97).unwrap();
            connection
                .execute(
                    "DELETE FROM setting WHERE key IN ('sessionDataRetentionDays', ?1)",
                    [PROVIDER_USAGE_RETENTION_KEY],
                )
                .unwrap();
            if let Some(value) = legacy_value {
                connection
                    .execute(
                        "INSERT INTO setting (key, value) VALUES ('sessionDataRetentionDays', ?1)",
                        [value],
                    )
                    .unwrap();
            }
        }
        original
            .upsert_sessions(
                &[
                    session("expired", NOW - 30 * DAY - 1),
                    session("boundary", NOW - 30 * DAY),
                ],
                &crate::agents::evidence_cohort(),
            )
            .unwrap();
        drop(original);

        let store = Store::open(directory.path()).unwrap();
        assert_eq!(
            store.settings_snapshot().session_data_retention_days,
            SESSION_DATA_RETENTION_DAYS_30,
            "{legacy_value:?}",
        );
        assert_eq!(store.apply_session_retention(NOW).unwrap().0, 1);
        assert_eq!(store.apply_session_retention(NOW).unwrap().0, 0);
        assert_eq!(
            store.recent_sessions(0, 100).unwrap()[0].key.session_id,
            "boundary"
        );
        drop(store);

        let reopened = Store::open(directory.path()).unwrap();
        assert_eq!(
            reopened.provider_usage_retention_cutoff_epoch(NOW).unwrap(),
            usage_days.map(|days| NOW - days * DAY),
            "{legacy_value:?}",
        );
    }
}

#[test]
#[cfg(feature = "analytics")]
fn settings_and_opt_out_signal_can_commit_as_one_durable_transition() {
    let store = store();
    store
        .set_analytics_identity("11111111-1111-4111-8111-111111111111")
        .unwrap();
    let mut disabled = store.settings().unwrap();
    disabled.analytics_enabled = false;

    let (previous, saved, ()) = store
        .replace_settings_with_transition(&disabled, |transaction, previous, saved| {
            assert!(previous.analytics_enabled);
            assert!(!saved.analytics_enabled);
            Store::queue_analytics_event_in(
                transaction,
                "antiburn.analytics_opted_out",
                "{\"anonymousId\":\"11111111-1111-4111-8111-111111111111\"}",
            )
        })
        .unwrap();

    assert!(previous.analytics_enabled);
    assert!(!saved.analytics_enabled);
    assert!(!store.settings().unwrap().analytics_enabled);
    assert!(store.analytics_opt_out_pending().unwrap());
}

#[test]
fn consent_grants_round_trip_and_revoke_individually() {
    let store = store();
    assert!(store.granted_dirs().unwrap().is_empty());

    store.grant_dir("Documents").unwrap();
    store.grant_dir("Desktop").unwrap();
    assert_eq!(store.granted_dirs().unwrap().len(), 2);

    // Re-granting refreshes the row rather than adding a second one.
    store.grant_dir("Documents").unwrap();
    assert_eq!(store.granted_dirs().unwrap().len(), 2);

    // Revoking is per directory, and revoking an absent one is a no-op.
    store.revoke_dir_grant("Documents").unwrap();
    store.revoke_dir_grant("Downloads").unwrap();
    assert_eq!(
        store.granted_dirs().unwrap(),
        std::collections::HashSet::from(["Desktop".to_string()])
    );
}

#[test]
fn bounded_project_publication_preserves_deferrals_and_rejects_stale_results() {
    let store = store();
    let session = session("deferred", 100);
    let (sessions, _) = store.upsert_sessions(&[session], &[]).unwrap();
    let (key, incarnation) = &sessions[0];
    let document = DeferredProtectedPath {
        protected_dir: "Documents".into(),
        cwd: "/home/avery/Documents/project".into(),
    };
    let generation = store.repository_policy_snapshot().unwrap().generation;
    assert_eq!(
        store
            .publish_session_project_deferrals(
                generation,
                HashMap::from([(key.clone(), (*incarnation, Some(document.clone())))]),
            )
            .unwrap(),
        RepositoryPolicyPublishOutcome::Published,
    );
    assert_eq!(
        store
            .publish_repository_refresh(generation, &[], Vec::new())
            .unwrap(),
        RepositoryPolicyPublishOutcome::Published,
    );
    store
        .publish_session_project_deferrals(generation, HashMap::new())
        .unwrap();
    assert_eq!(
        store.deferred_permission_dirs().unwrap(),
        [DeferredPermissionDir {
            dir: "Documents".into(),
            path_count: 1,
        }]
    );

    store.grant_dir("Documents").unwrap();
    assert_eq!(
        store
            .publish_session_project_deferrals(
                generation,
                HashMap::from([(key.clone(), (*incarnation, Some(document)))]),
            )
            .unwrap(),
        RepositoryPolicyPublishOutcome::Superseded,
    );
    assert!(store.deferred_permission_dirs().unwrap().is_empty());
    store.revoke_dir_grant("Documents").unwrap();
    assert!(store.deferred_permission_dirs().unwrap().is_empty());
}

#[test]
fn project_deferrals_track_exclusions_and_their_last_backing_session() {
    let store = store();
    let mut excluded = session("excluded", 100);
    let mut surviving = session("surviving", 101);
    let mut sibling = session("sibling", 102);
    let excluded_path = "/home/avery/Documents/project";
    let surviving_path = "/home/avery/Documents/project-other";
    excluded.cwd = Some(format!("{excluded_path}/src"));
    surviving.cwd = Some(surviving_path.into());
    sibling.cwd = Some(surviving_path.into());
    let (sessions, _) = store
        .upsert_sessions(&[excluded.clone(), surviving.clone(), sibling.clone()], &[])
        .unwrap();
    let repository = RepositoryRecord {
        key: "project".into(),
        repo_name: "project".into(),
        full_name: "avery/project".into(),
        status: "permission_denied".into(),
        repo_root: None,
        suspected_path: Some(excluded_path.into()),
        worktree_count: 0,
        session_count: 1,
        wsl_distro: None,
        enabled: true,
    };
    let observation = |cwd: &str| DeferredProtectedPath {
        cwd: cwd.into(),
        protected_dir: "Documents".into(),
    };
    let generation = store.repository_policy_snapshot().unwrap().generation;
    store
        .publish_repository_refresh(
            generation,
            &[repository],
            vec![RepositoryDeferral {
                path: observation(surviving_path),
                source: RepositoryDeferralSource::SessionCwd(surviving_path.into()),
            }],
        )
        .unwrap();
    store
        .publish_session_project_deferrals(
            generation,
            sessions
                .into_iter()
                .map(|(key, incarnation)| {
                    let path = if key == excluded.key {
                        "/home/avery/Documents/indirect"
                    } else {
                        surviving_path
                    };
                    (key, (incarnation, Some(observation(path))))
                })
                .collect(),
        )
        .unwrap();
    assert_eq!(store.deferred_permission_dirs().unwrap()[0].path_count, 2);
    store.set_repository_enabled("project", false).unwrap();
    assert_eq!(store.deferred_permission_dirs().unwrap()[0].path_count, 1);

    store.delete_session(&surviving.key).unwrap();
    assert_eq!(store.deferred_permission_dirs().unwrap()[0].path_count, 1);
    store.delete_session(&sibling.key).unwrap();
    assert!(store.deferred_permission_dirs().unwrap().is_empty());

    let (new_sessions, _) = store.upsert_sessions(&[surviving], &[]).unwrap();
    let (new_key, _) = &new_sessions[0];
    store
        .publish_session_project_deferrals(
            store.repository_policy_snapshot().unwrap().generation,
            HashMap::from([(
                new_key.clone(),
                (Incarnation(0), Some(observation(surviving_path))),
            )]),
        )
        .unwrap();
    assert!(store.deferred_permission_dirs().unwrap().is_empty());
}

#[test]
fn explicit_scan_root_removal_and_refresh_reconcile_project_deferrals() {
    let store = store();
    let desktop = "/home/avery/Desktop/code";
    let documents = "/home/avery/Documents/code";
    let deferral = |cwd: &str, dir: &str| RepositoryDeferral {
        path: DeferredProtectedPath {
            cwd: cwd.into(),
            protected_dir: dir.into(),
        },
        source: RepositoryDeferralSource::ScanRoot,
    };
    store.add_scan_root(desktop).unwrap();
    store.add_scan_root(documents).unwrap();
    store
        .publish_repository_refresh(
            store.repository_policy_snapshot().unwrap().generation,
            &[],
            vec![
                deferral(desktop, "Desktop"),
                deferral(documents, "Documents"),
            ],
        )
        .unwrap();
    assert_eq!(store.deferred_permission_dirs().unwrap().len(), 2);
    store.set_scan_root_enabled(desktop, false).unwrap();
    assert_eq!(store.deferred_permission_dirs().unwrap().len(), 1);
    assert_eq!(store.scan_root_entries().unwrap().len(), 2);
    store.remove_scan_root(desktop).unwrap();
    assert_eq!(
        store.deferred_permission_dirs().unwrap()[0].dir,
        "Documents"
    );
    store
        .publish_repository_refresh(
            store.repository_policy_snapshot().unwrap().generation,
            &[],
            Vec::new(),
        )
        .unwrap();
    assert!(store.deferred_permission_dirs().unwrap().is_empty());
}

#[test]
fn the_first_owned_publication_replaces_legacy_deferral_counts() {
    let store = store();

    store
        .set_deferred_permission_dirs(&[crate::dto::DeferredPermissionDir {
            dir: "Documents".to_string(),
            path_count: 3,
        }])
        .unwrap();
    assert_eq!(
        store.internal_value(crate::store::DEFERRED_PERMISSION_DIRS_KEY),
        Some(r#"[{"dir":"Documents","pathCount":3}]"#.to_string())
    );

    store
        .publish_repository_refresh(
            store.repository_policy_snapshot().unwrap().generation,
            &[],
            Vec::new(),
        )
        .unwrap();
    assert_eq!(
        store.internal_value(crate::store::DEFERRED_PERMISSION_DIRS_KEY),
        Some("[]".into())
    );
    assert!(store.deferred_permission_dirs().unwrap().is_empty());
}

#[test]
fn settings_default_before_anything_is_written_and_round_trip_after() {
    let store = store();
    let defaults = store.settings().unwrap();
    assert_eq!(defaults, AppSettings::default());
    assert!(defaults.launch_at_login);
    assert!(defaults.tray_icon_visible);
    assert!(defaults.dock_icon_visible);
    // On by default: fetching the reader's own usage from a provider they
    // already use, with a credential they already hold, is ordinary traffic,
    // not something that needs a first-run choice. See `live_usage_active`
    // for the onboarding gate that still applies regardless of this default.
    assert!(defaults.live_usage_enabled);
    // Analytics starts automatically only after onboarding completes.
    assert!(defaults.analytics_enabled);
    // Open by default, same reasoning: a reader who has limits to see should
    // see them without an extra click the first time they notice the section.
    assert!(defaults.overview_limits_expanded);
    // Closed by default, unlike the limits section: the skills table is a long
    // tail behind a summary, and opening it every time buries the rest.
    assert!(!defaults.skills_mcp_expanded);
    // Unfiltered by default: a fresh install shows every loaded session.
    assert_eq!(defaults.session_filter, "all");
    assert_eq!(
        defaults.session_data_retention_days,
        SESSION_DATA_RETENTION_DAYS_30
    );

    // Notifications default on, both kinds with them, so the two per-kind
    // preferences below are a real change rather than a re-statement.
    assert!(defaults.notifications_enabled);
    assert!(defaults.notify_update_available);
    assert!(defaults.notify_scan_failure);
    // Off by default: the Focus-status check needs its own macOS
    // authorization prompt, so the reader opts in first.
    assert!(!defaults.nudges_respect_dnd);
    // New settings include sessions from ordinary folders.
    assert!(defaults.include_non_repo_folders);
    assert!(!defaults.cloud_upload_enabled);

    let saved = store
        .save_settings(&AppSettings {
            theme: ThemePreference::Dark,
            interface_scale_percent: 125,
            activity_window_days: 14,
            session_data_retention_days: SESSION_DATA_RETENTION_DAYS_90,
            launch_at_login: true,
            tray_icon_visible: false,
            dock_icon_visible: true,
            auto_update: false,
            discovery_paused: true,
            include_non_repo_folders: true,
            cloud_upload_enabled: true,
            notifications_enabled: false,
            notify_update_available: false,
            notify_scan_failure: true,
            nudge_placement: NudgePlacement::TopRight,
            nudge_auto_dismiss_secs: 25,
            notification_sound: false,
            nudges_respect_dnd: true,
            disk_space_display: DiskSpaceDisplay::Always,
            disk_space_threshold_gb: 100,
            notify_disk_space_low: false,
            milestones_5h: Milestones::selected([75, 90]),
            milestones_weekly: Milestones::none(),
            live_usage_enabled: true,
            live_usage_started: true,
            sidebar_usage_pins: None,
            sidebar_usage_appearance: super::super::model::SidebarUsageAppearance::Dials,
            live_usage_hidden_providers: HiddenMeters::default(),
            disabled_agents: DisabledAgents::parse("windsurf,kiro"),
            analytics_enabled: false,
            overview_limits_expanded: false,
            skills_mcp_expanded: true,
            session_badge_metric: SessionBadgeMetric::WeeklyPercent,
            session_filter: "agent:codex".to_string(),
            working_week: WorkingWeek::Five,
        })
        .unwrap();
    assert_eq!(store.settings().unwrap(), saved);
    assert_eq!(saved.theme, ThemePreference::Dark);
    assert_eq!(saved.interface_scale_percent, 125);
    assert_eq!(saved.activity_window_days, 14);
    assert!(!saved.tray_icon_visible);
    assert!(saved.dock_icon_visible);
    assert_eq!(
        saved.session_data_retention_days,
        SESSION_DATA_RETENTION_DAYS_30
    );
    assert_eq!(saved.nudge_placement, NudgePlacement::TopRight);
    assert_eq!(saved.nudge_auto_dismiss_secs, 25);
    assert_eq!(saved.disk_space_display, DiskSpaceDisplay::Always);
    assert_eq!(saved.disk_space_threshold_gb, 100);
    // Stored and returned verbatim; this side does not validate the id.
    assert_eq!(saved.session_filter, "agent:codex");
    assert_eq!(saved.working_week, WorkingWeek::Five);
    let versioned =
        r#"v1:{"agents":["claude-code","codex"],"result":"failing","spend":"material"}"#;
    store
        .save_settings(&AppSettings {
            session_filter: versioned.to_string(),
            ..saved.clone()
        })
        .unwrap();
    assert_eq!(store.settings().unwrap().session_filter, versioned);
    // The empty milestone subset survives a round trip as "none selected",
    // not as a reset back to the defaults.
    assert!(!saved.milestones_weekly.any());
    assert!(saved.milestones_5h.contains(75) && !saved.milestones_5h.contains(50));
    assert!(saved.live_usage_enabled);
    // The disabled-agent set survives normalized to sorted slugs.
    assert_eq!(saved.disabled_agents.as_str(), "kiro,windsurf");
    assert!(!saved.overview_limits_expanded);
    // The two display preferences keep separate answers: this reader closed
    // the limits section and opened the skills table.
    assert!(saved.skills_mcp_expanded);
    assert!(saved.discovery_paused);
    assert!(saved.include_non_repo_folders);
    // Each notification preference is stored on its own key, so a reader who
    // silences the master switch keeps the per-kind choices they made.
    assert!(!saved.notifications_enabled);
    assert!(!saved.notify_update_available);
    assert!(saved.notify_scan_failure);
}

#[test]
fn an_explicit_launch_at_login_opt_out_overrides_the_default() {
    let store = store();
    let saved = store
        .save_settings(&AppSettings {
            launch_at_login: false,
            ..AppSettings::default()
        })
        .unwrap();

    assert!(!saved.launch_at_login);
    assert!(!store.settings().unwrap().launch_at_login);
}

#[test]
fn settings_restore_the_dock_when_both_presence_icons_are_hidden() {
    let store = store();
    let saved = store
        .save_settings(&AppSettings {
            tray_icon_visible: false,
            dock_icon_visible: false,
            ..AppSettings::default()
        })
        .unwrap();

    assert!(!saved.tray_icon_visible);
    assert!(saved.dock_icon_visible);
    assert_eq!(store.settings().unwrap(), saved);
}

#[test]
fn settings_snapshot_does_not_wait_for_the_database_connection() {
    let store = store();
    let connection = store.lock();
    let snapshot_store = store.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        sender.send(snapshot_store.settings_snapshot()).unwrap();
    });

    let snapshot = receiver
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("the settings snapshot stays independent from the database connection");
    drop(connection);
    reader.join().unwrap();

    assert_eq!(snapshot, AppSettings::default());
}

#[test]
fn settings_snapshot_tracks_commits_across_store_clones() {
    let store = store();
    let snapshot_store = store.clone();
    let saved = store
        .save_settings(&AppSettings {
            theme: ThemePreference::Dark,
            ..AppSettings::default()
        })
        .unwrap();

    assert_eq!(snapshot_store.settings_snapshot(), saved);
}

#[test]
fn settings_snapshot_ignores_a_rolled_back_transition() {
    let store = store();
    let before = store.settings_snapshot();
    let result: anyhow::Result<(AppSettings, AppSettings, ())> = store
        .replace_settings_with_transition(
            &AppSettings {
                theme: ThemePreference::Dark,
                ..AppSettings::default()
            },
            |_, _, _| anyhow::bail!("rollback"),
        );

    assert!(result.is_err());
    assert_eq!(store.settings_snapshot(), before);
}

#[test]
fn settings_snapshot_tracks_scale_and_preserving_writes() {
    let store = store();
    let snapshot_store = store.clone();
    let (_, scaled, ()) = store
        .update_settings_with(|settings| {
            settings.interface_scale_percent = 175;
            Ok(())
        })
        .unwrap();
    assert_eq!(snapshot_store.settings_snapshot(), scaled);

    let (_, saved, ()) = store
        .replace_settings_preserving_interface_scale(
            &AppSettings {
                theme: ThemePreference::Dark,
                interface_scale_percent: 100,
                ..AppSettings::default()
            },
            |_, _, _| Ok(()),
        )
        .unwrap();
    assert_eq!(saved.interface_scale_percent, 175);
    assert_eq!(saved.theme, ThemePreference::Dark);
    assert_eq!(snapshot_store.settings_snapshot(), saved);
    assert_eq!(store.settings().unwrap(), saved);
}

#[test]
fn settings_snapshot_ignores_failed_scale_preserving_write() {
    let store = store();
    let before = store.settings_snapshot();
    let result: anyhow::Result<(AppSettings, AppSettings, ())> = store
        .replace_settings_preserving_interface_scale(
            &AppSettings {
                theme: ThemePreference::Dark,
                ..AppSettings::default()
            },
            |_, _, _| anyhow::bail!("rollback"),
        );
    assert!(result.is_err());
    assert_eq!(store.settings_snapshot(), before);
    assert_eq!(store.settings().unwrap(), before);
}

#[test]
fn settings_replace_wrappers_fence_only_folder_policy_changes() {
    let store = store();
    let generation = store.repository_policy_snapshot().unwrap().generation;
    let (_, mut settings) = store.replace_settings(&AppSettings::default()).unwrap();
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        generation
    );

    settings.theme = ThemePreference::Dark;
    store.replace_settings(&settings).unwrap();
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        generation
    );

    settings.include_non_repo_folders = false;
    store.replace_settings(&settings).unwrap();
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        generation + 1
    );
    store.save_settings(&settings).unwrap();
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        generation + 1
    );

    settings.include_non_repo_folders = true;
    store.save_settings(&settings).unwrap();
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        generation + 2
    );
    assert_eq!(store.settings().unwrap(), settings);
    assert_eq!(store.settings_snapshot(), settings);
}

#[test]
fn settings_replace_with_fences_folder_policy_before_callback() {
    let store = store();
    let generation = store.repository_policy_snapshot().unwrap().generation;

    for (include_non_repo_folders, expected_generation) in [
        (false, generation + 1),
        (false, generation + 1),
        (true, generation + 2),
    ] {
        let (_, saved, observed_generation) = store
            .replace_settings_with(
                &AppSettings {
                    include_non_repo_folders,
                    ..AppSettings::default()
                },
                |transaction, saved| {
                    assert_eq!(super::settings::read_settings(transaction)?, *saved);
                    let observed_generation = read_repository_policy_generation(transaction)?;
                    assert_eq!(observed_generation, expected_generation);
                    Ok(observed_generation)
                },
            )
            .unwrap();
        assert_eq!(saved.include_non_repo_folders, include_non_repo_folders);
        assert_eq!(observed_generation, expected_generation);
        assert_eq!(
            store.repository_policy_snapshot().unwrap().generation,
            expected_generation
        );
    }
}

#[test]
fn settings_transition_fences_folder_policy_before_callback() {
    let store = store();
    let generation = store.repository_policy_snapshot().unwrap().generation;
    let (previous, saved, ()) = store
        .replace_settings_with_transition(
            &AppSettings {
                include_non_repo_folders: false,
                ..AppSettings::default()
            },
            |transaction, previous, saved| {
                assert!(previous.include_non_repo_folders);
                assert!(!saved.include_non_repo_folders);
                assert_eq!(super::settings::read_settings(transaction)?, *saved);
                assert_eq!(
                    read_repository_policy_generation(transaction)?,
                    generation + 1
                );
                Ok(())
            },
        )
        .unwrap();

    assert!(previous.include_non_repo_folders);
    assert!(!saved.include_non_repo_folders);
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        generation + 1
    );
    assert_eq!(store.settings_snapshot(), saved);
}

#[test]
fn settings_scale_preserving_writes_fence_only_folder_policy_changes() {
    let store = store();
    let generation = store.repository_policy_snapshot().unwrap().generation;
    store
        .update_settings(|settings| settings.interface_scale_percent = 175)
        .unwrap();
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        generation
    );

    for (include_non_repo_folders, expected_generation) in [
        (false, generation + 1),
        (false, generation + 1),
        (true, generation + 2),
    ] {
        let (_, saved, ()) = store
            .replace_settings_preserving_interface_scale(
                &AppSettings {
                    include_non_repo_folders,
                    interface_scale_percent: 100,
                    ..AppSettings::default()
                },
                |transaction, previous, saved| {
                    assert_eq!(previous.interface_scale_percent, 175);
                    assert_eq!(saved.interface_scale_percent, 175);
                    assert_eq!(super::settings::read_settings(transaction)?, *saved);
                    assert_eq!(
                        read_repository_policy_generation(transaction)?,
                        expected_generation
                    );
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(saved.include_non_repo_folders, include_non_repo_folders);
        assert_eq!(saved.interface_scale_percent, 175);
        assert_eq!(store.settings_snapshot(), saved);
        assert_eq!(
            store.repository_policy_snapshot().unwrap().generation,
            expected_generation
        );
    }
}

#[test]
fn settings_update_wrappers_fence_only_folder_policy_changes() {
    let store = store();
    let generation = store.repository_policy_snapshot().unwrap().generation;

    for (include_non_repo_folders, expected_generation) in [
        (false, generation + 1),
        (false, generation + 1),
        (true, generation + 2),
    ] {
        let (_, saved, result) = store
            .update_settings_with(|settings| {
                settings.include_non_repo_folders = include_non_repo_folders;
                settings.theme = ThemePreference::Dark;
                Ok("updated")
            })
            .unwrap();
        assert_eq!(result, "updated");
        assert_eq!(saved.include_non_repo_folders, include_non_repo_folders);
        assert_eq!(store.settings().unwrap(), saved);
        assert_eq!(
            store.repository_policy_snapshot().unwrap().generation,
            expected_generation
        );
    }
    for (include_non_repo_folders, expected_generation) in [
        (false, generation + 3),
        (false, generation + 3),
        (true, generation + 4),
    ] {
        store
            .update_settings(|settings| {
                settings.include_non_repo_folders = include_non_repo_folders
            })
            .unwrap();
        assert_eq!(
            store.repository_policy_snapshot().unwrap().generation,
            expected_generation
        );
    }

    let before = store.settings().unwrap();
    let result = store.update_settings_with(|settings| -> anyhow::Result<()> {
        settings.include_non_repo_folders = true;
        anyhow::bail!("invalid settings")
    });
    assert_eq!(result.unwrap_err().to_string(), "invalid settings");
    assert_eq!(store.settings().unwrap(), before);
    assert_eq!(store.settings_snapshot(), before);
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        generation + 4
    );
}

#[test]
fn settings_folder_policy_generation_rolls_back_with_transaction_callbacks() {
    for preserve_interface_scale in [false, true] {
        let store = store();
        store
            .update_settings(|settings| {
                settings.interface_scale_percent = 175;
                settings.include_non_repo_folders = true;
            })
            .unwrap();
        let before = store.settings().unwrap();
        let generation = store.repository_policy_snapshot().unwrap().generation;
        let requested = AppSettings {
            include_non_repo_folders: false,
            ..before.clone()
        };
        let apply = |transaction: &rusqlite::Transaction<'_>,
                     previous: &AppSettings,
                     saved: &AppSettings|
         -> anyhow::Result<()> {
            assert_eq!(*previous, before);
            assert!(!saved.include_non_repo_folders);
            assert_eq!(super::settings::read_settings(transaction)?, *saved);
            assert_eq!(
                read_repository_policy_generation(transaction)?,
                generation + 1
            );
            anyhow::bail!("rollback folder policy")
        };
        let result = if preserve_interface_scale {
            store.replace_settings_preserving_interface_scale(&requested, apply)
        } else {
            store.replace_settings_with_transition(&requested, apply)
        };

        assert_eq!(result.unwrap_err().to_string(), "rollback folder policy");
        assert_eq!(store.settings().unwrap(), before);
        assert_eq!(store.settings_snapshot(), before);
        assert_eq!(
            store.repository_policy_snapshot().unwrap().generation,
            generation
        );
    }
}

#[test]
fn settings_write_failure_rolls_back_folder_policy_generation() {
    let store = store();
    let before = store.settings().unwrap();
    let generation = store.repository_policy_snapshot().unwrap().generation;
    store
        .lock()
        .execute_batch(
            "CREATE TRIGGER reject_settings_write BEFORE INSERT ON setting
             WHEN NEW.key = 'workingWeek'
             BEGIN SELECT RAISE(ABORT, 'settings write failure'); END;",
        )
        .unwrap();

    let result = store.update_settings_with(|settings| {
        settings.include_non_repo_folders = true;
        settings.theme = ThemePreference::Dark;
        Ok(())
    });

    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("settings write failure")
    );
    assert_eq!(store.settings().unwrap(), before);
    assert_eq!(store.settings_snapshot(), before);
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        generation
    );
}

#[test]
fn settings_policy_generation_failure_rolls_back_preferences() {
    let store = store();
    let before = store.settings().unwrap();
    let generation = store.repository_policy_snapshot().unwrap().generation;
    store
        .lock()
        .execute_batch(&format!(
            "CREATE TRIGGER reject_policy_generation BEFORE INSERT ON setting
             WHEN NEW.key = '{REPOSITORY_POLICY_GENERATION_KEY}'
             BEGIN SELECT RAISE(ABORT, 'policy generation failure'); END;"
        ))
        .unwrap();

    let result = store.update_settings(|settings| settings.include_non_repo_folders = false);

    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("policy generation failure")
    );
    assert_eq!(store.settings().unwrap(), before);
    assert_eq!(store.settings_snapshot(), before);
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        generation
    );
}

#[test]
fn settings_repair_malformed_stored_presence_values() {
    let store = store();
    {
        let connection = store.lock();
        connection
            .execute(
                "INSERT INTO setting (key, value) VALUES (?1, ?2)",
                params!["trayIconVisible", "false"],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO setting (key, value) VALUES (?1, ?2)",
                params!["dockIconVisible", "false"],
            )
            .unwrap();
    }

    let settings = store.settings().unwrap();

    assert!(!settings.tray_icon_visible);
    assert!(settings.dock_icon_visible);
}

#[test]
fn migration_preserves_legacy_live_usage_activation() {
    // A fresh install starts collection by default.
    let fresh = store();
    assert!(fresh.settings().unwrap().live_usage_started);

    // An install that finished setup before `internal:liveUsageStarted`
    // existed wrote only `onboardingCompleted`. Nothing should change for it:
    // live usage stays exactly as active as it already was.
    let older_install = store();
    {
        let connection = older_install.lock();
        connection
            .execute(
                "INSERT INTO setting (key, value) VALUES (?1, ?2)",
                params!["onboardingCompleted", "true"],
            )
            .unwrap();
    }
    older_install
        .lock()
        .execute_batch(super::super::schema::MIGRATIONS[92])
        .unwrap();
    assert!(older_install.settings().unwrap().live_usage_started);
}

#[test]
fn updating_settings_merges_against_the_latest_stored_value() {
    let store = store();
    store
        .save_settings(&AppSettings {
            theme: ThemePreference::Dark,
            auto_update: false,
            ..AppSettings::default()
        })
        .unwrap();

    let (previous, saved) = store
        .update_settings(|settings| {
            settings.activity_window_days = 14;
            settings.launch_at_login = false;
        })
        .unwrap();

    assert_eq!(previous.theme, ThemePreference::Dark);
    assert!(!previous.auto_update);
    assert_eq!(saved.theme, ThemePreference::Dark);
    assert!(!saved.auto_update);
    assert_eq!(saved.activity_window_days, 14);
    assert!(!saved.launch_at_login);
    assert_eq!(store.settings().unwrap(), saved);
}

/// Open a store at v71, run `seed` on its connection, and migrate to the latest version.
fn migrate_to_latest(seed: &str) -> Store {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    for &sql in &super::schema::MIGRATIONS[..71] {
        connection.execute_batch(sql).unwrap();
    }
    connection.pragma_update(None, "user_version", 71).unwrap();
    connection.execute_batch(seed).unwrap();
    Store::from_connection(
        connection,
        std::path::Path::new("/tmp/antiburn-v72-disabled-agents").to_path_buf(),
    )
    .unwrap()
}

const V72_SESSIONS: &str = "INSERT INTO session (environment_key, agent, session_id, source_kind,
        source_label, first_seen_at, last_seen_at, incarnation)
    VALUES ('native', 'codex', 'a', 'file', 'a', 'now', 'now', 1),
           ('native', 'cursor', 'b', 'file', 'b', 'now', 'now', 1);";

#[test]
fn v72_keeps_only_disabled_agents_that_have_sessions() {
    let store = migrate_to_latest(&format!(
        "{V72_SESSIONS}
         INSERT INTO setting (key, value)
         VALUES ('disabledAgents', 'amp-code, Cursor,,codex,pi,cursor');"
    ));

    assert_eq!(
        store.schema_version().unwrap(),
        crate::store::schema::MIGRATIONS.len() as i64
    );
    assert_eq!(
        store.settings().unwrap().disabled_agents.as_str(),
        "codex,cursor"
    );
}

#[test]
fn v72_clears_a_disabled_list_with_no_session_agents() {
    let store = migrate_to_latest(
        "INSERT INTO setting (key, value) VALUES ('disabledAgents', 'amp-code,pi');",
    );

    assert_eq!(
        store.schema_version().unwrap(),
        crate::store::schema::MIGRATIONS.len() as i64
    );
    assert!(!store.settings().unwrap().disabled_agents.any());
}

#[test]
fn v72_leaves_an_empty_or_missing_disabled_list_alone() {
    let empty =
        migrate_to_latest("INSERT INTO setting (key, value) VALUES ('disabledAgents', '');");
    assert!(!empty.settings().unwrap().disabled_agents.any());

    let missing = migrate_to_latest(V72_SESSIONS);
    assert_eq!(missing.internal_value("disabledAgents"), None);
    assert!(!missing.settings().unwrap().disabled_agents.any());
}

#[test]
fn cloud_preference_defaults_off_and_preserves_saved_folder_opt_out() {
    let store = store();
    assert!(!store.settings().unwrap().cloud_upload_enabled);
    let saved = AppSettings {
        cloud_upload_enabled: true,
        include_non_repo_folders: false,
        ..AppSettings::default()
    };
    store.save_settings(&saved).unwrap();
    assert_eq!(store.settings().unwrap(), saved);
    let mut disabled = saved;
    disabled.cloud_upload_enabled = false;
    store.save_settings(&disabled).unwrap();
    assert_eq!(store.settings().unwrap(), disabled);
}

#[test]
fn sidebar_usage_preferences_preserve_order_scope_and_explicit_empty() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    let mut settings = store.settings().unwrap();
    assert!(settings.sidebar_usage_pins.is_none());
    settings.sidebar_usage_appearance = super::super::model::SidebarUsageAppearance::Bars;
    settings.sidebar_usage_pins = Some(vec![super::super::model::SidebarUsagePin {
        account: "account:anthropic:test".into(),
        provider: "anthropic".into(),
        name: "Claude".into(),
        window: "seven-day".into(),
        scope: Some("sonnet".into()),
        label: "Weekly".into(),
    }]);
    let mut second = settings.sidebar_usage_pins.as_ref().unwrap()[0].clone();
    second.scope = Some("opus".into());
    settings.sidebar_usage_pins.as_mut().unwrap().push(second);
    store.save_settings(&settings).unwrap();
    drop(store);
    let store = Store::open(directory.path()).unwrap();
    assert_eq!(store.settings().unwrap(), settings);
    settings.sidebar_usage_pins = Some(vec![]);
    store.save_settings(&settings).unwrap();
    drop(store);
    let store = Store::open(directory.path()).unwrap();
    assert_eq!(store.settings().unwrap().sidebar_usage_pins, Some(vec![]));
}

#[test]
fn usage_default_migration_preserves_explicit_opt_outs() {
    for enabled in [true, false] {
        let store = store();
        let settings = AppSettings {
            live_usage_started: false,
            live_usage_enabled: enabled,
            live_usage_hidden_providers: HiddenMeters::parse("anthropic"),
            ..AppSettings::default()
        };
        store.save_settings(&settings).unwrap();
        store
            .lock()
            .execute_batch(super::super::schema::MIGRATIONS[93])
            .unwrap();
        let saved = store.settings().unwrap();
        assert!(saved.live_usage_started);
        assert_eq!(saved.live_usage_active(), enabled);
        assert_eq!(
            saved.live_usage_hidden_providers,
            settings.live_usage_hidden_providers
        );
    }
}

#[test]
fn sidebar_patch_preserves_concurrent_settings_in_both_write_orders() {
    use super::super::model::{SidebarUsageAppearance, SidebarUsagePatch};
    for sidebar_first in [false, true] {
        let store = store();
        let mut stale_settings = store.settings().unwrap();
        stale_settings.notifications_enabled = false;
        stale_settings.analytics_enabled = false;
        let sidebar = || {
            store
                .patch_sidebar_usage(SidebarUsagePatch {
                    sidebar_usage_pins: Some(vec![]),
                    sidebar_usage_appearance: Some(SidebarUsageAppearance::Bars),
                })
                .unwrap();
        };
        let preferences = || {
            store
                .replace_settings_preserving_interface_scale(&stale_settings, |_, _, _| Ok(()))
                .unwrap();
        };
        if sidebar_first {
            sidebar();
            preferences();
        } else {
            preferences();
            sidebar();
        }
        let saved = store.settings().unwrap();
        assert!(!saved.notifications_enabled);
        assert!(!saved.analytics_enabled);
        assert_eq!(saved.sidebar_usage_pins, Some(vec![]));
        assert_eq!(saved.sidebar_usage_appearance, SidebarUsageAppearance::Bars);
        assert_eq!(store.settings_snapshot(), saved);
        store
            .patch_sidebar_usage(SidebarUsagePatch {
                sidebar_usage_pins: None,
                sidebar_usage_appearance: Some(SidebarUsageAppearance::Dials),
            })
            .unwrap();
        assert_eq!(store.settings().unwrap().sidebar_usage_pins, Some(vec![]));
    }
}
