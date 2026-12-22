use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use antiburn_local::analysis::{
    ContextSourceEvidence, CoverageReason, EvidenceSource, EvidenceValue, LoadedSource,
    SessionEvidenceAccumulator, SourceCapabilities, SourceKind, SourceOrigin, ToolDefinition,
    TurnFacts,
};

use super::*;

fn roots() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("home");
    let project = temporary.path().join("project");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&project).unwrap();
    (temporary, home, project)
}

#[test]
fn inventory_stops_probing_after_live_policy_revocation() {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    for (agent, first, denied) in [
        (AgentKind::Claude, ".claude.json", ".claude/settings.json"),
        (AgentKind::Codex, ".codex/config.toml", ".agents/skills"),
    ] {
        let (_temporary, home, project) = roots();
        let home = home.canonicalize().unwrap();
        for path in [
            ".claude/settings.json",
            ".codex/config.toml",
            ".agents/skills/review/SKILL.md",
        ] {
            let path = home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(
                &path,
                if path.extension().unwrap() == "json" {
                    "{}"
                } else {
                    ""
                },
            )
            .unwrap();
        }
        fs::write(home.join(".claude.json"), "{}").unwrap();
        let context = ConfigContext::native_workspace(agent, &home, &project, &project);
        let observed = Arc::new(Mutex::new(Vec::new()));
        let current = Arc::new(AtomicBool::new(true));
        let admission = ConfigReadAdmission::new({
            let observed = observed.clone();
            let current = current.clone();
            let denied = home.join(denied);
            move |path| {
                observed.lock().unwrap().push(path.to_owned());
                if path == denied {
                    current.store(false, Ordering::Relaxed);
                }
                true
            }
        });
        assert!(matches!(
            ResourceInventory::discover_with_admission(
                &context,
                [],
                None,
                Some((&admission, &|| current.load(Ordering::Relaxed)))
            ),
            Err(ConfigUnavailableReason::UnsafePath)
        ));
        let observed = observed.lock().unwrap();
        assert!(
            observed
                .iter()
                .filter(|path| **path == home.join(first))
                .count()
                >= 4
        );
        assert_eq!(observed.last(), Some(&home.join(denied)));
    }
}

#[test]
fn inventory_keeps_admitted_resources_when_one_path_is_denied() {
    let (_temporary, home, _) = roots();
    let home = home.canonicalize().unwrap();
    fs::create_dir(home.join(".claude")).unwrap();
    fs::write(
        home.join(".claude.json"),
        r#"{"mcpServers":{"safe":{"command":"safe"}}}"#,
    )
    .unwrap();
    let denied = home.join(".claude/settings.json");
    fs::write(&denied, "{}").unwrap();
    let admission = ConfigReadAdmission::new(move |path| path != denied);
    let inventory = ResourceInventory::discover_with_admission(
        &ConfigContext::native(AgentKind::Claude, &home, None),
        [],
        None,
        Some((&admission, &|| true)),
    )
    .unwrap();
    assert!(
        inventory
            .resources
            .iter()
            .any(|resource| resource.canonical_name == "safe")
    );
    assert!(inventory.issues.iter().any(|issue| {
        issue.reason == InventoryIssueReason::Config(ConfigUnavailableReason::UnsafePath)
    }));
}

#[test]
fn inventory_discards_resources_when_policy_changes_during_indexed_merge() {
    let (_temporary, home, _) = roots();
    let home = home.canonicalize().unwrap();
    let context = ConfigContext::native(AgentKind::Claude, &home, None);
    let admission = ConfigReadAdmission::new(|_| true);
    let current = std::cell::Cell::new(true);
    let indexed = std::iter::from_fn(|| {
        current.set(false);
        None::<IndexedResourceEvidence<'_>>
    });
    assert!(matches!(
        discover_inventory(
            &context,
            indexed,
            Some((&admission, &|| current.get())),
            None
        ),
        Err(ConfigUnavailableReason::UnsafePath)
    ));
    assert!(!current.get());
}

#[test]
fn indexed_identity_aliases_cover_all_native_agents() {
    let cases = [
        (AgentKind::Claude, "claude-code"),
        (AgentKind::Codex, "codex"),
        (AgentKind::OpenCode, "opencode"),
        (AgentKind::Pi, "pi"),
        (AgentKind::Cursor, "cursor-ide"),
        (AgentKind::Copilot, "github-copilot"),
        (AgentKind::Cline, "cline"),
        (AgentKind::Kiro, "kiro-cli"),
        (AgentKind::AmpCode, "amp-code"),
        (AgentKind::Antigravity, "antigravity"),
        (AgentKind::Windsurf, "devin"),
    ];
    for (agent, identity) in cases {
        assert!(
            evidence_agent_matches(agent, identity),
            "{agent:?}/{identity}"
        );
    }
}

fn write(path: &Path, value: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, value).unwrap();
}

fn resource<'a>(
    inventory: &'a ResourceInventory,
    kind: ResourceKind,
    name: &str,
    scope: ResourceScope,
) -> &'a AdvisoryResource {
    inventory
        .resources
        .iter()
        .find(|resource| {
            resource.kind == kind && resource.canonical_name == name && resource.scope == scope
        })
        .unwrap_or_else(|| panic!("missing {kind:?} {name} {scope:?}"))
}

#[test]
fn claude_inventory_reads_standard_resources_and_controls() {
    let (_temporary, home, project) = roots();
    write(
        &home.join(".claude.json"),
        r#"{"mcpServers":{"global-docs":{"command":"docs"}}}"#,
    );
    write(
        &project.join(".mcp.json"),
        r#"{"mcpServers":{"project-docs":{"command":"docs"}}}"#,
    );
    write(
        &home.join(".claude/skills/review/SKILL.md"),
        "---\nname: review\ndescription: Review code.\n---\nPrivate body.\n",
    );
    write(
        &home.join(".claude/settings.json"),
        r#"{"skillOverrides":{"review":"off"},"permissions":{"deny":["WebSearch"]}}"#,
    );

    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Claude, &home, Some(project)),
        [],
    )
    .unwrap();

    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "global-docs",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Enabled
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "project-docs",
            ResourceScope::Project
        )
        .enabled,
        EnabledState::Enabled
    );
    let skill = resource(
        &inventory,
        ResourceKind::Skill,
        "review",
        ResourceScope::Global,
    );
    assert_eq!(skill.enabled, EnabledState::Disabled);
    assert_eq!(skill.definition_tokens, Some(6));
    assert_eq!(
        skill.provenance,
        vec![
            ResourceProvenance::StandardConfig,
            ResourceProvenance::StandardDirectory
        ]
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::BuiltInTool,
            "WebSearch",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Disabled
    );
    assert!(!home.join(".claude/settings.json.bak").exists());
}

#[test]
fn report_rechecks_global_skills_and_applies_workspace_controls() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let (_temporary, home, project) = roots();
    let home = home.canonicalize().unwrap();
    let path = home.join(".claude/skills/review/SKILL.md");
    write(&path, "---\nname: review\ndescription: Short.\n---\n");
    write(
        &project.join(".claude/settings.json"),
        r#"{"skillOverrides":{"review":"off"}}"#,
    );
    let visits = Arc::new(AtomicUsize::new(0));
    let observed = visits.clone();
    let admission = ConfigReadAdmission::new(move |candidate| {
        if candidate == path {
            observed.fetch_add(1, Ordering::Relaxed);
        }
        true
    });
    let cache = ReportSkillRoots::default();
    let discover = |context: &ConfigContext| {
        ResourceInventory::discover_with_skill_roots(
            context,
            [],
            None,
            Some((&admission, &|| true)),
            Some(&cache),
        )
        .unwrap()
    };
    let global = discover(&ConfigContext::native(AgentKind::Claude, &home, None));
    assert_eq!(cache.reads.get(), 1);
    let first = visits.load(Ordering::Relaxed);
    assert!(first > 0);
    let local = discover(&ConfigContext::native_workspace(
        AgentKind::Claude,
        &home,
        &project,
        &project,
    ));
    assert!(visits.load(Ordering::Relaxed) > first);
    assert_eq!(cache.reads.get(), if cfg!(unix) { 1 } else { 2 });
    #[cfg(unix)]
    assert_eq!(cache.walks.get(), 1);
    let tokens = |inventory: &ResourceInventory| {
        resource(
            inventory,
            ResourceKind::Skill,
            "review",
            ResourceScope::Global,
        )
        .definition_tokens
    };
    assert!(tokens(&global).is_some());
    assert_eq!(tokens(&local), tokens(&global));
    assert_eq!(
        resource(
            &global,
            ResourceKind::Skill,
            "review",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Enabled
    );
    assert_eq!(
        resource(&local, ResourceKind::Skill, "review", ResourceScope::Global).enabled,
        EnabledState::Enabled
    );
    assert_eq!(
        resource(
            &local,
            ResourceKind::Skill,
            "review",
            ResourceScope::Project
        )
        .enabled,
        EnabledState::Disabled
    );
}

#[cfg(unix)]
#[test]
fn report_reuses_only_matching_global_roots_and_reapplies_settings() {
    let (_temporary, home, project) = roots();
    write(&home.join(".claude/skills/review/SKILL.md"), "review");
    let cache = ReportSkillRoots::default();
    let discover = |context: &ConfigContext, cache: &ReportSkillRoots| {
        ResourceInventory::discover_with_skill_roots(context, [], None, None, Some(cache)).unwrap()
    };
    let mut context = ConfigContext::native(AgentKind::Claude, &home, None);
    discover(&context, &cache);
    write(
        &home.join(".claude/settings.json"),
        r#"{"skillOverrides":{"review":"off"}}"#,
    );
    write(&project.join(".claude/skills/local/SKILL.md"), "local");
    context = ConfigContext::native_workspace(AgentKind::Claude, &home, &project, &project);
    let inventory = discover(&context, &cache);
    assert_eq!(cache.walks.get(), 1);
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::Skill,
            "review",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Disabled
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::Skill,
            "local",
            ResourceScope::Project
        )
        .enabled,
        EnabledState::Enabled
    );
    context.granted_dirs.insert("Documents".into());
    discover(&context, &cache);
    assert_eq!(cache.walks.get(), 2);
    context.agent = AgentKind::Cursor;
    discover(&context, &cache);
    assert_eq!(cache.walks.get(), 3);
    let next_report = ReportSkillRoots::default();
    discover(&context, &next_report);
    assert_eq!(next_report.walks.get(), 1);
    assert_eq!(next_report.reads.get(), 1);
}

#[cfg(unix)]
#[test]
fn cached_root_detects_nested_additions_and_rejects_symlink_replacements() {
    use std::os::unix::fs::symlink;

    let (_temporary, home, project) = roots();
    let category = home.join(".claude/skills/category");
    let review = category.join("review");
    write(&review.join("SKILL.md"), "review");
    let context = ConfigContext::native(AgentKind::Claude, &home, None);
    let cache = ReportSkillRoots::default();
    let discover = || {
        ResourceInventory::discover_with_skill_roots(&context, [], None, None, Some(&cache))
            .unwrap()
    };
    assert_eq!(discover().resources.len(), 1);
    assert_eq!(discover().resources.len(), 1);
    assert_eq!(cache.walks.get(), 1);
    write(&category.join("added/SKILL.md"), "added");
    assert_eq!(discover().resources.len(), 2);
    assert_eq!(cache.walks.get(), 2);
    let outside = project.join("review");
    fs::rename(&review, &outside).unwrap();
    symlink(outside, review).unwrap();
    let inventory = discover();
    assert_eq!(inventory.resources.len(), 1);
    assert_eq!(inventory.resources[0].canonical_name, "added");
    let uncached =
        ResourceInventory::discover_with_skill_roots(&context, [], None, None, None).unwrap();
    assert_eq!(inventory.issues, uncached.issues);
    assert!(
        inventory.issues.iter().any(|issue| matches!(
            issue,
            InventoryIssue {
                kind: Some(ResourceKind::Skill),
                scope: ResourceScope::Global,
                reason: InventoryIssueReason::Config(
                    ConfigUnavailableReason::UnsafePath | ConfigUnavailableReason::SymlinkTarget
                ),
            }
        )),
        "{:?}",
        inventory.issues
    );
}

#[test]
fn cached_skill_tokens_cannot_bypass_admission_or_restore_removed_definitions() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let (_temporary, home, _) = roots();
    let home = home.canonicalize().unwrap();
    let path = home.join(".claude/skills/category/review/SKILL.md");
    write(&path, "---\nname: review\ndescription: Short.\n---\n");
    let context = ConfigContext::native(AgentKind::Claude, &home, None);
    let cache = ReportSkillRoots::default();
    let allowed = Arc::new(AtomicBool::new(true));
    let admission = ConfigReadAdmission::new({
        let allowed = allowed.clone();
        let path = path.clone();
        move |candidate| candidate != path || allowed.load(Ordering::Relaxed)
    });
    let discover = || {
        ResourceInventory::discover_with_skill_roots(
            &context,
            [],
            None,
            Some((&admission, &|| true)),
            Some(&cache),
        )
        .unwrap()
    };
    let has_review = |inventory: &ResourceInventory| {
        inventory
            .resources
            .iter()
            .any(|r| r.canonical_name == "review")
    };
    assert!(has_review(&discover()));
    assert_eq!(cache.reads.get(), 1);
    allowed.store(false, Ordering::Relaxed);
    let denied = discover();
    assert!(!has_review(&denied));
    assert_eq!(cache.reads.get(), 1);
    assert!(denied.issues.contains(&InventoryIssue {
        kind: Some(ResourceKind::Skill),
        scope: ResourceScope::Global,
        reason: InventoryIssueReason::Config(ConfigUnavailableReason::UnsafePath),
    }));
    allowed.store(true, Ordering::Relaxed);
    write(&path, "---\nname: review\n---\n");
    assert_eq!(
        resource(
            &discover(),
            ResourceKind::Skill,
            "review",
            ResourceScope::Global
        )
        .definition_tokens,
        None
    );
    assert_eq!(cache.reads.get(), 2);
    fs::remove_file(path).unwrap();
    write(&home.join(".claude/skills/category/added/SKILL.md"), "new");
    let updated = discover();
    assert!(!has_review(&updated));
    assert!(
        updated
            .resources
            .iter()
            .any(|r| r.canonical_name == "added")
    );
    assert_eq!(cache.reads.get(), 3);
}

#[cfg(unix)]
#[test]
fn global_skill_replay_stops_when_the_report_policy_changes() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let (_temporary, home, _) = roots();
    let home = home.canonicalize().unwrap();
    let first = home.join(".claude/skills/first/SKILL.md");
    let second = home.join(".claude/skills/second/SKILL.md");
    write(&first, "first");
    write(&second, "second");
    let context = ConfigContext::native(AgentKind::Claude, &home, None);
    let cache = ReportSkillRoots::default();
    ResourceInventory::discover_with_skill_roots(&context, [], None, None, Some(&cache)).unwrap();
    let current = Arc::new(AtomicBool::new(true));
    let admission = ConfigReadAdmission::new({
        let current = current.clone();
        move |path| {
            assert_ne!(path, second);
            if path == first {
                current.store(false, Ordering::Relaxed);
            }
            true
        }
    });
    assert_eq!(
        ResourceInventory::discover_with_skill_roots(
            &context,
            [],
            None,
            Some((&admission, &|| current.load(Ordering::Relaxed))),
            Some(&cache),
        ),
        Err(ConfigUnavailableReason::UnsafePath)
    );
    assert_eq!(cache.walks.get(), 1);
}

#[cfg(unix)]
#[test]
fn report_does_not_cache_a_truncated_skill_directory() {
    let (_temporary, home, _) = roots();
    let root = home.join(".claude/skills");
    for index in 0..=MAX_DIRECTORY_ENTRIES {
        fs::create_dir_all(root.join(index.to_string())).unwrap();
    }
    let context = ConfigContext::native(AgentKind::Claude, &home, None);
    let cache = ReportSkillRoots::default();
    let inventory =
        ResourceInventory::discover_with_skill_roots(&context, [], None, None, Some(&cache))
            .unwrap();
    assert!(inventory.issues.contains(&InventoryIssue {
        kind: Some(ResourceKind::Skill),
        scope: ResourceScope::Global,
        reason: InventoryIssueReason::ResourceCapExceeded,
    }));
    assert!(cache.roots.borrow().is_empty());
}

#[cfg(unix)]
#[test]
fn full_skill_cache_accepts_new_definitions_and_refreshes_edits() {
    let (_temporary, home, _) = roots();
    let path = home.join(".claude/skills/review/SKILL.md");
    write(&path, "---\nname: review\ndescription: Short.\n---\n");
    let metadata = fs::metadata(&path).unwrap();
    let context = ConfigContext::native(AgentKind::Claude, &home, None);
    let cache = ReportSkillRoots::default();
    cache
        .definitions
        .borrow_mut()
        .extend((0..MAX_CACHED_SKILL_DEFINITIONS).map(|i| {
            (
                home.join(i.to_string()),
                (skill_version(&metadata).unwrap(), None),
            )
        }));
    let discover = || {
        ResourceInventory::discover_with_skill_roots(&context, [], None, None, Some(&cache))
            .unwrap();
        assert_eq!(
            cache.definitions.borrow().len(),
            MAX_CACHED_SKILL_DEFINITIONS
        );
    };
    discover();
    discover();
    assert_eq!(cache.reads.get(), 1);
    write(&path, "---\nname: review\n---\n");
    discover();
    discover();
    assert_eq!(cache.reads.get(), 2);
}

#[cfg(unix)]
#[test]
fn cached_skill_tokens_reject_replacements_with_matching_size_and_mtime() {
    let (_temporary, home, _) = roots();
    let path = home.join(".claude/skills/review/SKILL.md");
    write(&path, "---\nname: review\ndescription: Short.\n---\n");
    let context = ConfigContext::native(AgentKind::Claude, &home, None);
    let cache = ReportSkillRoots::default();
    let tokens = || {
        let inventory =
            ResourceInventory::discover_with_skill_roots(&context, [], None, None, Some(&cache))
                .unwrap();
        resource(
            &inventory,
            ResourceKind::Skill,
            "review",
            ResourceScope::Global,
        )
        .definition_tokens
    };
    assert!(tokens().is_some());
    let before = fs::metadata(&path).unwrap();
    let replacement = home.join("replacement");
    write(
        &replacement,
        "---\nname: review\nother_field: Short.\n---\n",
    );
    fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
    assert_eq!(before.len(), fs::metadata(&replacement).unwrap().len());
    fs::rename(replacement, path).unwrap();
    assert_eq!(tokens(), None);
    assert_eq!(tokens(), None);
    assert_eq!(cache.reads.get(), 2);
}

#[test]
fn skill_refresh_applies_overrides_and_detects_replaced_or_removed_definitions() {
    let (_temporary, home, _) = roots();
    let context = ConfigContext::native(AgentKind::Claude, &home, None);
    let path = home.join(".claude/skills/review/SKILL.md");
    let refresh = || advisory_resource_inventory(&context, []).unwrap();
    let listing = |inventory: &ResourceInventory| {
        resource(
            inventory,
            ResourceKind::Skill,
            "review",
            ResourceScope::Global,
        )
        .clone()
    };
    write(&path, "---\nname: review\ndescription: Short.\n---\n");
    let first = listing(&refresh());
    assert!(first.definition_tokens.is_some());
    assert_eq!(first, listing(&refresh()));
    write(
        &home.join(".claude/settings.json"),
        r#"{"skillOverrides":{"review":"off"}}"#,
    );
    assert_eq!(listing(&refresh()).enabled, EnabledState::Disabled);
    write(&path, "---\nname: review\ndescription: |\n---\n");
    assert_eq!(listing(&refresh()).definition_tokens, None);
    fs::remove_file(path).unwrap();
    fs::remove_file(home.join(".claude/settings.json")).unwrap();
    assert!(
        refresh()
            .resources
            .iter()
            .all(|item| item.kind != ResourceKind::Skill)
    );
}

#[test]
fn skill_estimate_uses_only_frontmatter_listing_fields() {
    let first =
        skill_listing_tokens(b"---\ntitle: Review\ndescription: Review code.\n---\nShort body.\n");
    let second = skill_listing_tokens(
        b"---\ntitle: Review\ndescription: Review code.\n---\nA much longer private body that must not affect the listing estimate.\n",
    );

    assert_eq!(first, Some(6));
    assert_eq!(second, first);
    assert_eq!(
        skill_listing_tokens(b"---\nname: Review\n---\nPrivate body.\n"),
        None
    );
}

#[test]
fn partial_skill_inventory_preserves_deterministic_names_and_listing_limits() {
    let (_temporary, home, project) = roots();
    let skills = home.join(".claude/skills");
    for (name, text) in [
        (
            "review",
            "---\nname: review\ndescription: Review code.\n---\nPrivate body.\n",
        ),
        ("malformed", "---\ndescription: [\n---\n"),
        (
            "missing-description",
            "---\nname: missing-description\n---\nPrivate body.\n",
        ),
    ] {
        write(&skills.join(name).join("SKILL.md"), text);
    }
    let invalid_utf8 = skills.join("invalid-utf8/SKILL.md");
    write(&invalid_utf8, "");
    fs::write(&invalid_utf8, b"\xff").unwrap();
    let oversized = skills.join("oversized/SKILL.md");
    write(&oversized, "");
    fs::write(&oversized, vec![b'x'; 256 * 1024 + 1]).unwrap();
    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Claude, &home, Some(project)),
        [],
    )
    .unwrap();
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::Skill,
            "review",
            ResourceScope::Global
        )
        .definition_tokens,
        Some(6)
    );
    for name in ["malformed", "missing-description", "invalid-utf8"] {
        let skill = resource(&inventory, ResourceKind::Skill, name, ResourceScope::Global);
        assert_eq!(skill.enabled, EnabledState::Enabled);
        assert_eq!(skill.definition_tokens, None);
    }
    assert!(
        !inventory
            .resources
            .iter()
            .any(|resource| resource.canonical_name == "oversized")
    );
    assert!(inventory.issues.contains(&InventoryIssue {
        kind: Some(ResourceKind::Skill),
        scope: ResourceScope::Global,
        reason: InventoryIssueReason::Config(ConfigUnavailableReason::FileTooLarge),
    }));
}

#[test]
fn claude_exact_mcp_tool_permission_is_not_a_built_in_candidate() {
    let (_temporary, home, project) = roots();
    write(
        &home.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["mcp__docs__search"]}}"#,
    );

    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Claude, &home, Some(project)),
        [],
    )
    .unwrap();

    assert!(!inventory.resources.iter().any(|candidate| {
        candidate.kind == ResourceKind::BuiltInTool
            && candidate.canonical_name == "mcp__docs__search"
    }));
}

#[test]
fn legacy_opencode_parser_keeps_a_direct_server_named_servers() {
    let (_temporary, home, project) = roots();
    write(
        &home.join(".config/opencode/opencode.json"),
        r#"{"mcp":{"servers":{"command":"serve","enabled":true}}}"#,
    );

    let context = ConfigContext::native(AgentKind::OpenCode, &home, Some(project));
    assert_eq!(
        advisory_resource_inventory(&context, []),
        Err(ConfigUnavailableReason::RuntimeOverride)
    );
    let inventory = discover_inventory(&context, [], None, None)
        .unwrap()
        .finish();

    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "servers",
            ResourceScope::Global,
        )
        .enabled,
        EnabledState::Enabled
    );
}

#[test]
fn json_mcp_enabled_and_disabled_fields_must_agree() {
    let (_temporary, home, project) = roots();
    write(
        &home.join(".claude.json"),
        r#"{
            "mcpServers": {
                "enabled": {"command": "one", "enabled": true},
                "disabled": {"command": "two", "disabled": true},
                "complement": {"command": "three", "enabled": true, "disabled": false},
                "disabled-complement": {"command": "three-b", "enabled": false, "disabled": true},
                "conflict": {"command": "four", "enabled": true, "disabled": true},
                "same": {"command": "five", "enabled": false, "disabled": false},
                "invalid": {"command": "six", "enabled": "yes"},
                "invalid-disabled": {"command": "seven", "disabled": "no"}
            }
        }"#,
    );

    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Claude, &home, Some(project)),
        [],
    )
    .unwrap();

    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "enabled",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Enabled
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "disabled",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Disabled
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "complement",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Enabled
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "disabled-complement",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Disabled
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "conflict",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Unknown
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "same",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Unknown
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "invalid-disabled",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Unknown
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "invalid",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Unknown
    );
    assert!(inventory.issues.contains(&InventoryIssue {
        kind: Some(ResourceKind::McpServer),
        scope: ResourceScope::Global,
        reason: InventoryIssueReason::ConflictingDefinition,
    }));
    assert!(inventory.issues.contains(&InventoryIssue {
        kind: Some(ResourceKind::McpServer),
        scope: ResourceScope::Global,
        reason: InventoryIssueReason::UnsupportedShape,
    }));
}

#[test]
fn skill_traversal_budget_stops_recursive_descent() {
    let mut builder = InventoryBuilder::new(&ConfigContext::native(
        AgentKind::Claude,
        std::env::temp_dir(),
        None,
    ));
    let mut directories_remaining = 0;
    enumerate_skill_directory(
        &mut builder,
        Path::new("missing"),
        Path::new("."),
        ResourceScope::Global,
        &mut directories_remaining,
    );
    assert!(builder.issues.contains(&InventoryIssue {
        kind: Some(ResourceKind::Skill),
        scope: ResourceScope::Global,
        reason: InventoryIssueReason::ResourceCapExceeded,
    }));
}

#[test]
fn codex_inventory_uses_trusted_layers_and_default_enabled_mcp() {
    let (_temporary, home, project) = roots();
    let canonical_project = project.canonicalize().unwrap();
    write(
        &home.join(".codex/config.toml"),
        &format!(
            "[mcp_servers.global]\ncommand = \"global\"\n\n[projects.{}]\ntrust_level = \"trusted\"\n",
            toml_edit::Value::from(canonical_project.to_string_lossy().as_ref())
        ),
    );
    write(
        &project.join(".codex/config.toml"),
        "[mcp_servers.project]\ncommand = \"project\"\n",
    );
    write(
        &project.join(".agents/skills/review/SKILL.md"),
        "---\nname: review\ndescription: Review code.\n---\n",
    );

    let inventory = advisory_resource_inventory(
        &ConfigContext::native_workspace(AgentKind::Codex, &home, &project, &project),
        [],
    )
    .unwrap();

    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "global",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Enabled
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "project",
            ResourceScope::Project
        )
        .enabled,
        EnabledState::Enabled
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::Skill,
            "review",
            ResourceScope::Project
        )
        .enabled,
        EnabledState::Enabled
    );
}

#[test]
fn legacy_opencode_parser_merges_jsonc_mcp_tools_and_skill_roots() {
    let (_temporary, home, project) = roots();
    write(
        &home.join(".config/opencode/opencode.jsonc"),
        r#"{
          // Current resource controls.
          "mcp": {"docs": {"command": "docs"}},
          "tools": {"websearch": false, "read": true},
        }"#,
    );
    write(
        &project.join(".opencode/skills/review/SKILL.md"),
        "---\nname: review\ndescription: Review code.\n---\n",
    );

    let context = ConfigContext::native(AgentKind::OpenCode, &home, Some(project));
    assert_eq!(
        advisory_resource_inventory(&context, []),
        Err(ConfigUnavailableReason::RuntimeOverride)
    );
    let inventory = discover_inventory(&context, [], None, None)
        .unwrap()
        .finish();

    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "docs",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Enabled
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::BuiltInTool,
            "websearch",
            ResourceScope::Global
        )
        .enabled,
        EnabledState::Disabled
    );
    resource(
        &inventory,
        ResourceKind::Skill,
        "review",
        ResourceScope::Project,
    );
}

#[test]
fn pi_inventory_replaces_global_tools_and_requires_the_pinned_mcp_package() {
    let (_temporary, home, project) = roots();
    write(
        &home.join(".pi/agent/settings.json"),
        r#"{"defaultTools":["read","bash"]}"#,
    );
    write(
        &project.join(".pi/settings.json"),
        r#"{"defaultTools":["edit"],"packages":["npm:pi-mcp-extension@1.5.0"]}"#,
    );
    write(
        &project.join(".pi/npm/node_modules/pi-mcp-extension/package.json"),
        r#"{"name":"pi-mcp-extension","version":"1.5.0","pi":{"extensions":["./src/index.ts"]}}"#,
    );
    write(
        &project.join(".pi/mcp.json"),
        r#"{"mcpServers":{"docs":{"command":"docs","lifecycle":"eager"},"lazy":{"command":"lazy"}}}"#,
    );
    write(
        &project.join(".pi/skills/review/SKILL.md"),
        "---\nname: review\ndescription: Review code.\n---\n",
    );

    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Pi, &home, Some(project)),
        [],
    )
    .unwrap();

    assert!(inventory.resources.iter().all(|resource| {
        resource.kind != ResourceKind::BuiltInTool || resource.canonical_name == "edit"
    }));
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "docs",
            ResourceScope::Project
        )
        .enabled,
        EnabledState::Enabled
    );
    assert_eq!(
        resource(
            &inventory,
            ResourceKind::McpServer,
            "lazy",
            ResourceScope::Project
        )
        .enabled,
        EnabledState::Unknown
    );
    assert!(inventory.issues.contains(&InventoryIssue {
        kind: Some(ResourceKind::McpServer),
        scope: ResourceScope::Project,
        reason: InventoryIssueReason::DynamicSource,
    }));
    resource(
        &inventory,
        ResourceKind::Skill,
        "review",
        ResourceScope::Project,
    );
}

#[test]
fn phase_eight_inventories_each_vendor_mcp_and_skill_root_by_scope() {
    let (_temporary, home, project) = roots();
    let cases = [
        (AgentKind::Cursor, ".cursor/mcp.json", ".cursor/skills"),
        (
            AgentKind::Copilot,
            ".copilot/mcp-config.json",
            ".copilot/skills",
        ),
        (AgentKind::Cline, ".cline/mcp.json", ".cline/skills"),
        (AgentKind::Kiro, ".kiro/settings/mcp.json", ".kiro/skills"),
        (
            AgentKind::AmpCode,
            ".config/amp/settings.json",
            ".config/amp/skills",
        ),
        (
            AgentKind::Antigravity,
            ".gemini/config/mcp_config.json",
            ".gemini/config/skills",
        ),
        (
            AgentKind::Windsurf,
            ".config/devin/mcp_config.json",
            ".config/devin/skills",
        ),
    ];
    for (agent, global_mcp, global_skills) in cases {
        write(
            &home.join(global_mcp),
            if agent == AgentKind::AmpCode {
                r#"{"amp.mcpServers":{"global":{"command":"global"}}}"#
            } else {
                r#"{"mcpServers":{"global":{"command":"global"}}}"#
            },
        );
        write(
            &project.join(match agent {
                AgentKind::Copilot => ".github/mcp.json",
                AgentKind::Antigravity => ".agents/mcp_config.json",
                _ => match agent {
                    AgentKind::Cursor => ".cursor/mcp.json",
                    AgentKind::Cline => ".cline/mcp.json",
                    AgentKind::Kiro => ".kiro/settings/mcp.json",
                    AgentKind::AmpCode => ".amp/settings.json",
                    AgentKind::Windsurf => ".devin/mcp_config.json",
                    _ => unreachable!(),
                },
            }),
            if agent == AgentKind::Copilot {
                r#"{"servers":{"project":{"type":"stdio","command":"project","disabled":true}}}"#
            } else {
                r#"{"mcpServers":{"project":{"command":"project","disabled":true}}}"#
            },
        );
        write(
            &home.join(format!("{global_skills}/global/SKILL.md")),
            "---\nname: global\ndescription: Global skill.\n---\n",
        );
        write(
            &project.join(match agent {
                AgentKind::Copilot | AgentKind::Antigravity | AgentKind::Windsurf => {
                    ".agents/skills/project/SKILL.md"
                }
                AgentKind::Cursor => ".cursor/skills/project/SKILL.md",
                AgentKind::Cline => ".cline/skills/project/SKILL.md",
                AgentKind::Kiro => ".kiro/skills/project/SKILL.md",
                AgentKind::AmpCode => ".agents/skills/project/SKILL.md",
                _ => unreachable!(),
            }),
            "---\nname: project\ndescription: Project skill.\n---\n",
        );
        let inventory = advisory_resource_inventory(
            &ConfigContext::native(agent, &home, Some(project.clone())),
            [],
        )
        .unwrap();
        assert_eq!(
            resource(
                &inventory,
                ResourceKind::McpServer,
                "global",
                ResourceScope::Global
            )
            .enabled,
            EnabledState::Enabled,
            "{agent:?}"
        );
        assert_eq!(
            resource(
                &inventory,
                ResourceKind::McpServer,
                "project",
                ResourceScope::Project
            )
            .enabled,
            EnabledState::Disabled,
            "{agent:?}"
        );
        if agent == AgentKind::Copilot {
            assert!(!inventory.resources.iter().any(|resource| {
                resource.kind == ResourceKind::McpServer && resource.canonical_name == "servers"
            }));
        }
        resource(
            &inventory,
            ResourceKind::Skill,
            "global",
            ResourceScope::Global,
        );
        resource(
            &inventory,
            ResourceKind::Skill,
            "project",
            ResourceScope::Project,
        );
    }
}

#[test]
fn shared_agents_skill_root_is_merged_once_with_agent_root() {
    let (_temporary, home, project) = roots();
    write(
        &home.join(".agents/skills/review/SKILL.md"),
        "---\nname: review\ndescription: Review code.\n---\n",
    );
    write(
        &home.join(".cursor/skills/review/SKILL.md"),
        "---\nname: review\ndescription: Review code.\n---\n",
    );
    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Cursor, &home, Some(project)),
        [],
    )
    .unwrap();
    let review = resource(
        &inventory,
        ResourceKind::Skill,
        "review",
        ResourceScope::Global,
    );
    assert_eq!(review.provenance.len(), 1);
    assert_eq!(review.definition_tokens, Some(6));
}

#[test]
fn indexed_resources_merge_with_current_candidates_and_keep_partial_limits() {
    let (_temporary, home, project) = roots();
    write(
        &home.join(".claude/skills/review/SKILL.md"),
        "---\nname: review\n---\n",
    );
    let mut evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: "claude".into(),
        session_id: "session".into(),
        kind: SourceKind::File,
        capabilities: SourceCapabilities::claude(),
    })
    .evidence(&TurnFacts::default());
    let loaded = LoadedSource {
        description: None,
        configured: false,
        available: true,
        injected: true,
        invoked: false,
        token_count: Some(10),
        origin: EvidenceValue::Complete(SourceOrigin::User),
    };
    let mut skills = BTreeMap::new();
    skills.insert("review".into(), loaded.clone());
    let mut mcp_servers = BTreeMap::new();
    mcp_servers.insert("docs".into(), loaded);
    let mut tools = BTreeMap::new();
    tools.insert(
        "Read".into(),
        ToolDefinition {
            tokens: 50,
            invoked: false,
            deferred: false,
        },
    );
    evidence.context_sources = EvidenceValue::Partial {
        observed: ContextSourceEvidence {
            skills,
            mcp_servers,
            skill_coverage: EvidenceValue::Complete(()),
            mcp_coverage: EvidenceValue::Complete(()),
            tool_definitions: EvidenceValue::Complete(tools),
        },
        reason: CoverageReason::CapExceeded,
    };

    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Claude, &home, Some(project)),
        [IndexedResourceEvidence {
            evidence: &evidence,
            scope: ResourceScope::Project,
        }],
    )
    .unwrap();

    let skill = resource(
        &inventory,
        ResourceKind::Skill,
        "review",
        ResourceScope::Global,
    );
    assert_eq!(skill.enabled, EnabledState::Enabled);
    assert_eq!(
        skill.provenance,
        vec![
            ResourceProvenance::StandardDirectory,
            ResourceProvenance::IndexedSession
        ]
    );
    resource(
        &inventory,
        ResourceKind::McpServer,
        "docs",
        ResourceScope::Global,
    );
    resource(
        &inventory,
        ResourceKind::BuiltInTool,
        "Read",
        ResourceScope::Project,
    );
    for kind in [
        ResourceKind::McpServer,
        ResourceKind::BuiltInTool,
        ResourceKind::Skill,
    ] {
        assert!(inventory.issues.contains(&InventoryIssue {
            kind: Some(kind),
            scope: ResourceScope::Project,
            reason: InventoryIssueReason::PartialIndexedEvidence(CoverageReason::CapExceeded),
        }));
    }
}

#[test]
fn indexed_evidence_from_another_agent_is_ignored() {
    let (_temporary, home, project) = roots();
    let mut evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: "codex".into(),
        session_id: "session".into(),
        kind: SourceKind::File,
        capabilities: SourceCapabilities::codex(),
    })
    .evidence(&TurnFacts::default());
    let mut mcp_servers = BTreeMap::new();
    mcp_servers.insert(
        "wrong-agent".into(),
        LoadedSource {
            description: None,
            configured: false,
            available: true,
            injected: true,
            invoked: false,
            token_count: None,
            origin: EvidenceValue::Unsupported,
        },
    );
    evidence.context_sources = EvidenceValue::Complete(ContextSourceEvidence {
        skills: BTreeMap::new(),
        mcp_servers,
        skill_coverage: EvidenceValue::Complete(()),
        mcp_coverage: EvidenceValue::Complete(()),
        tool_definitions: EvidenceValue::Unsupported,
    });

    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Claude, &home, Some(project)),
        [IndexedResourceEvidence {
            evidence: &evidence,
            scope: ResourceScope::Project,
        }],
    )
    .unwrap();

    assert!(
        !inventory
            .resources
            .iter()
            .any(|resource| resource.canonical_name == "wrong-agent")
    );
}

#[test]
fn malformed_sources_keep_valid_candidates_and_add_a_limit() {
    let (_temporary, home, project) = roots();
    write(&home.join(".claude.json"), r#"{"mcpServers":{"docs":{}}}"#);
    write(&project.join(".mcp.json"), "not json");

    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Claude, &home, Some(project)),
        [],
    )
    .unwrap();

    resource(
        &inventory,
        ResourceKind::McpServer,
        "docs",
        ResourceScope::Global,
    );
    assert!(inventory.issues.iter().any(|issue| {
        issue.scope == ResourceScope::Project
            && issue.reason
                == InventoryIssueReason::Config(ConfigUnavailableReason::MalformedConfig)
    }));
}

#[cfg(unix)]
#[test]
fn symlinked_skill_roots_are_limits_and_are_not_followed() {
    use std::os::unix::fs::symlink;

    let (_temporary, home, project) = roots();
    let outside = home.join("outside");
    write(&outside.join("secret/SKILL.md"), "---\nname: secret\n---\n");
    fs::create_dir_all(home.join(".claude")).unwrap();
    symlink(&outside, home.join(".claude/skills")).unwrap();

    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Claude, &home, Some(project)),
        [],
    )
    .unwrap();

    assert!(
        !inventory
            .resources
            .iter()
            .any(|resource| resource.canonical_name == "secret")
    );
    assert!(inventory.issues.contains(&InventoryIssue {
        kind: Some(ResourceKind::Skill),
        scope: ResourceScope::Global,
        reason: InventoryIssueReason::Config(ConfigUnavailableReason::SymlinkTarget),
    }));
}

#[test]
fn resource_caps_are_independent_by_kind_and_scope() {
    let mut builder = InventoryBuilder::new(&ConfigContext::native(
        AgentKind::Claude,
        std::env::temp_dir(),
        None,
    ));
    for index in 0..MAX_RESOURCES {
        builder.add(
            ResourceKind::Skill,
            &format!("skill-{index:04}"),
            EnabledState::Enabled,
            ResourceScope::Global,
            ResourceProvenance::StandardDirectory,
        );
        builder.add(
            ResourceKind::McpServer,
            &format!("server-{index:04}"),
            EnabledState::Enabled,
            ResourceScope::Global,
            ResourceProvenance::StandardConfig,
        );
    }

    let inventory = builder.finish();
    assert_eq!(inventory.resources.len(), MAX_RESOURCES * 2);
    assert!(inventory.issues.is_empty());
}

#[test]
fn unsupported_indexed_sources_add_kind_specific_limits() {
    let (_temporary, home, project) = roots();
    let mut evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: "claude".into(),
        session_id: "session".into(),
        kind: SourceKind::File,
        capabilities: SourceCapabilities::claude(),
    })
    .evidence(&TurnFacts::default());
    evidence.context_sources = EvidenceValue::Unsupported;

    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Claude, &home, Some(project)),
        [IndexedResourceEvidence {
            evidence: &evidence,
            scope: ResourceScope::Project,
        }],
    )
    .unwrap();

    for kind in [
        ResourceKind::McpServer,
        ResourceKind::BuiltInTool,
        ResourceKind::Skill,
    ] {
        assert!(inventory.issues.contains(&InventoryIssue {
            kind: Some(kind),
            scope: ResourceScope::Project,
            reason: InventoryIssueReason::UnsupportedShape,
        }));
    }
}

#[test]
fn unknown_indexed_origins_remain_unknown_scope() {
    let (_temporary, home, project) = roots();
    let mut evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: "claude".into(),
        session_id: "session".into(),
        kind: SourceKind::File,
        capabilities: SourceCapabilities::claude(),
    })
    .evidence(&TurnFacts::default());
    evidence.context_sources = EvidenceValue::Complete(ContextSourceEvidence {
        skills: BTreeMap::from([(
            "plugin:review".into(),
            LoadedSource {
                description: None,
                configured: false,
                available: true,
                injected: true,
                invoked: false,
                token_count: None,
                origin: EvidenceValue::Complete(SourceOrigin::Unknown),
            },
        )]),
        mcp_servers: BTreeMap::new(),
        skill_coverage: EvidenceValue::Complete(()),
        mcp_coverage: EvidenceValue::Complete(()),
        tool_definitions: EvidenceValue::Complete(BTreeMap::new()),
    });

    let inventory = advisory_resource_inventory(
        &ConfigContext::native(AgentKind::Claude, &home, Some(project)),
        [IndexedResourceEvidence {
            evidence: &evidence,
            scope: ResourceScope::Project,
        }],
    )
    .unwrap();

    resource(
        &inventory,
        ResourceKind::Skill,
        "plugin:review",
        ResourceScope::Unknown,
    );
}
