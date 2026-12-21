use std::collections::BTreeMap;

use antiburn_local::analysis::{
    ContextSourceEvidence, EvidenceSource, EvidenceValue, RawSource, SessionEvidenceAccumulator,
    SessionInput, SourceCapabilities, SourceFormat, SourceKind, ToolDefinition, ToolEvidence,
    ToolUse, TurnFacts, reader_for,
};
use antiburn_local::insights::{SessionTokenBurnEvidence, TokenBurnSourceEvidence};

use super::*;

fn evidence(agent: AgentKind, session_id: &str) -> SessionEvidence {
    SessionEvidenceAccumulator::new(EvidenceSource {
        agent: agent.slug().into(),
        session_id: session_id.into(),
        kind: SourceKind::File,
        capabilities: match agent {
            AgentKind::Claude => SourceCapabilities::claude(),
            AgentKind::Codex => SourceCapabilities::codex(),
            AgentKind::OpenCode => SourceCapabilities::opencode(),
            AgentKind::Pi => SourceCapabilities::pi(),
            AgentKind::Cursor => SourceCapabilities::cursor(),
            AgentKind::Antigravity => SourceCapabilities::antigravity(),
            _ => unreachable!(),
        },
    })
    .evidence(&TurnFacts::default())
}

#[test]
fn resource_assessment_agents_include_every_supported_inventory_agent() {
    assert_eq!(
        resource_assessment_agents(),
        [
            AgentKind::Claude,
            AgentKind::Codex,
            AgentKind::Cursor,
            AgentKind::Copilot,
            AgentKind::Cline,
            AgentKind::OpenCode,
            AgentKind::Kiro,
            AgentKind::AmpCode,
            AgentKind::Antigravity,
            AgentKind::Windsurf,
            AgentKind::Pi,
        ]
    );
}

fn inventory(agent: AgentKind, resources: Vec<AdvisoryResource>) -> ResourceInventory {
    ResourceInventory {
        agent,
        resources,
        issues: Vec::new(),
    }
}

fn candidate(
    agent: AgentKind,
    kind: ResourceKind,
    name: &str,
    scope: ResourceScope,
) -> AdvisoryResource {
    AdvisoryResource {
        agent,
        kind,
        canonical_name: name.into(),
        enabled: EnabledState::Enabled,
        scope,
        provenance: vec![crate::agent_config::ResourceProvenance::StandardConfig],
        definition_tokens: None,
    }
}

fn report() -> EfficiencyReport {
    use antiburn_local::insights::{
        CoverageCounts, EfficiencyReportAccumulator, ReportContext, ReportWindow,
    };

    EfficiencyReportAccumulator::new().finish(ReportContext {
        environment_key: "native".into(),
        window: ReportWindow {
            start_epoch: 0,
            end_epoch: 1,
        },
        computed_at_epoch: 1,
        parser_revision: 0,
        analyzer_revision: 0,
        evidence_schema_revision: 0,
        coverage: CoverageCounts::default(),
    })
}

fn report_with_tokens(tokens: u128) -> EfficiencyReport {
    use antiburn_local::insights::{
        CoverageCounts, EfficiencyReportAccumulator, ReportContext, ReportWindow,
    };

    let mut accumulator = EfficiencyReportAccumulator::new();
    let mut token_evidence = SessionTokenBurnEvidence::default();
    token_evidence.total_tokens = Some(tokens);
    accumulator
        .observe_session_with_token_burn(evidence(AgentKind::Claude, "tokens"), token_evidence);
    accumulator.finish(ReportContext {
        environment_key: "native".into(),
        window: ReportWindow {
            start_epoch: 0,
            end_epoch: 1,
        },
        computed_at_epoch: 1,
        parser_revision: 0,
        analyzer_revision: 0,
        evidence_schema_revision: 0,
        coverage: CoverageCounts::default(),
    })
}

fn set_complete_empty_sources(evidence: &mut SessionEvidence) {
    evidence.context_sources = EvidenceValue::Complete(ContextSourceEvidence {
        skills: BTreeMap::new(),
        mcp_servers: BTreeMap::new(),
        skill_coverage: EvidenceValue::Complete(()),
        mcp_coverage: EvidenceValue::Complete(()),
        tool_definitions: EvidenceValue::Complete(BTreeMap::new()),
    });
    evidence.tools = EvidenceValue::Complete(ToolEvidence {
        by_name: BTreeMap::new(),
    });
}

fn production_resource_evidence(agent: AgentKind) -> SessionEvidence {
    let (agent_name, source_format, source) = match agent {
        AgentKind::Codex => (
            "codex",
            SourceFormat::CodexRolloutJsonl,
            include_str!(
                "../../../../../../crates/antiburn-local/tests/fixtures/codex_characterization/resource_exposure.jsonl"
            ),
        ),
        AgentKind::Cursor => (
            "cursor",
            SourceFormat::CursorCliAgentJsonl,
            include_str!(
                "../../../../../../crates/antiburn-local/tests/fixtures/cursor_characterization/unclassified_resource_calls.jsonl"
            ),
        ),
        AgentKind::Antigravity => (
            "antigravity",
            SourceFormat::AntigravityBrainJsonl,
            include_str!(
                "../../../../../../crates/antiburn-local/tests/fixtures/antigravity_characterization/unclassified_resource_calls.jsonl"
            ),
        ),
        _ => unreachable!(),
    };
    let input = SessionInput {
        agent: agent_name.into(),
        session_id: "resource-calls".into(),
        source: RawSource::Jsonl(source.to_owned()),
        fork_parent_session_id: None,
        source_format,
    };
    let reader = reader_for(agent_name);
    let mut accumulator = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: agent_name.into(),
        session_id: input.session_id.clone(),
        kind: SourceKind::Jsonl,
        capabilities: reader.capabilities(&input),
    });
    let outcome = reader.visit(&input, &mut accumulator).unwrap();
    accumulator.observe_source_outcome(outcome);
    accumulator.evidence(&TurnFacts::default())
}

fn observe_complete_session(
    builder: &mut ResourceAssessmentBuilder,
    agent: AgentKind,
    session_id: &str,
    project_root: Option<&Path>,
) {
    let mut session = evidence(agent, session_id);
    set_complete_empty_sources(&mut session);
    builder.observe_session("native", agent, session_id, project_root, &session, None);
}

#[test]
fn codex_invocation_without_a_listing_blocks_a_finding_but_does_not_identify_a_skill() {
    let agent = AgentKind::Codex;
    let evidence = production_resource_evidence(agent);
    let EvidenceValue::Complete(sources) = &evidence.context_sources else {
        panic!("expected Codex resource evidence");
    };
    assert!(sources.skills["verify"].invoked);
    assert_eq!(sources.skills["verify"].origin, EvidenceValue::Unsupported);

    for positive_only in [false, true] {
        let mut builder = ResourceAssessmentBuilder::default();
        observe_complete_session(&mut builder, agent, "eligible", None);
        if positive_only {
            builder.observe_positive_uses("native", agent, "use", None, &evidence, None);
        } else {
            builder.observe_session("native", agent, "use", None, &evidence, None);
        }
        builder.observe_inventory(
            inventory(
                agent,
                vec![candidate(
                    agent,
                    ResourceKind::Skill,
                    "verify",
                    ResourceScope::Global,
                )],
            ),
            None,
        );
        let assessment = builder.finish(&report());
        let skills = assessment.detector(DetectorId::UnusedSkills).unwrap();
        assert_eq!(skills.candidate_count, 1);
        assert_eq!(skills.used_count, 0);
        assert!(skills.targets.is_empty());
        assert!(skills.unavailable);
        assert!(skills.estimated_token_burn_basis_points.is_none());
    }
}

#[test]
fn unresolved_short_skill_name_suppresses_possible_namespaces_without_crediting_use() {
    let codex = production_resource_evidence(AgentKind::Codex);
    for agent in [AgentKind::Codex, AgentKind::Claude] {
        let mut session = evidence(agent, "use");
        session.context_sources = codex.context_sources.clone();
        let mut builder = ResourceAssessmentBuilder::default();
        builder.observe_session("native", agent, "use", None, &session, None);
        let skills = ["first:verify", "second:verify", "first:review"]
            .map(|name| candidate(agent, ResourceKind::Skill, name, ResourceScope::Global));
        builder.observe_inventory(inventory(agent, skills.into()), None);

        let assessment = builder.finish(&report());
        let skills = assessment.detector(DetectorId::UnusedSkills).unwrap();
        assert_eq!(skills.candidate_count, 3);
        assert_eq!(skills.used_count, 0);
        assert_eq!(skills.targets.len(), 1);
        assert_eq!(skills.targets[0].canonical_name, "first:review");
    }
}

#[test]
fn partial_origins_keep_scoped_findings_but_block_clean_when_all_invoked() {
    use antiburn_local::analysis::{CoverageReason, LoadedSource};

    let agent = AgentKind::Codex;
    let root = Path::new("repo");
    for (origin, expected) in [
        (
            SourceOrigin::Project,
            ResourceAssessmentScope::Project(root.into()),
        ),
        (SourceOrigin::User, ResourceAssessmentScope::Global),
        (SourceOrigin::Bundled, ResourceAssessmentScope::Global),
    ] {
        let mut session = evidence(agent, "partial");
        set_complete_empty_sources(&mut session);
        let source = LoadedSource {
            description: None,
            configured: true,
            available: true,
            injected: true,
            invoked: false,
            token_count: None,
            origin: EvidenceValue::Partial {
                observed: origin,
                reason: CoverageReason::IncompleteTail,
            },
        };
        session
            .context_sources
            .as_complete_mut()
            .unwrap()
            .skills
            .insert("verify".into(), source);
        let assess = |session: &SessionEvidence| {
            let mut builder = ResourceAssessmentBuilder::default();
            builder.observe_inventory(inventory(agent, Vec::new()), None);
            builder.observe_session("native", agent, "partial", Some(root), session, None);
            builder.finish(&report())
        };
        let assessment = assess(&session);
        let skills = assessment.detector(DetectorId::UnusedSkills).unwrap();
        assert_eq!(skills.targets.len(), 1);
        assert_eq!(skills.targets[0].scope, expected);
        assert!(!skills.unavailable);

        let mut invoked = session.clone();
        let sources = invoked.context_sources.as_complete_mut().unwrap();
        sources.skills.get_mut("verify").unwrap().invoked = true;
        let assessment = assess(&invoked);
        let skills = assessment.detector(DetectorId::UnusedSkills).unwrap();
        assert!(skills.targets.is_empty());
        assert!(!skills.clean);
        assert!(skills.unavailable);

        let sources = invoked.context_sources.as_complete_mut().unwrap();
        sources.skills.get_mut("verify").unwrap().origin = EvidenceValue::Complete(origin);
        let assessment = assess(&invoked);
        assert!(assessment.detector(DetectorId::UnusedSkills).unwrap().clean);

        session.tools = EvidenceValue::Partial {
            observed: ToolEvidence {
                by_name: BTreeMap::new(),
            },
            reason: CoverageReason::IncompleteTail,
        };
        let assessment = assess(&session);
        let skills = assessment.detector(DetectorId::UnusedSkills).unwrap();
        assert!(skills.targets.is_empty());
        assert!(skills.unavailable);
    }
}

#[test]
fn unresolved_use_blocks_global_and_local_duplicates_only_in_possible_scopes() {
    let agent = AgentKind::Codex;
    let a = Path::new("repo-a");
    let b = Path::new("repo-b");
    for (origin, root, remaining) in [
        (
            EvidenceValue::Unsupported,
            Some(a),
            vec![ResourceAssessmentScope::Project(b.into())],
        ),
        (EvidenceValue::Unsupported, None, vec![]),
        (
            EvidenceValue::Complete(SourceOrigin::Project),
            None,
            vec![ResourceAssessmentScope::Global],
        ),
    ] {
        let mut builder = ResourceAssessmentBuilder::default();
        for project in [a, b] {
            observe_complete_session(
                &mut builder,
                agent,
                project.to_str().unwrap(),
                Some(project),
            );
            builder.observe_inventory(
                inventory(
                    agent,
                    vec![
                        candidate(agent, ResourceKind::Skill, "verify", ResourceScope::Project),
                        candidate(agent, ResourceKind::Skill, "verify", ResourceScope::Global),
                    ],
                ),
                Some(project),
            );
        }
        let mut evidence = production_resource_evidence(agent);
        let sources = evidence.context_sources.as_complete_mut().unwrap();
        sources.skills.get_mut("verify").unwrap().origin = origin;
        builder.observe_session("native", agent, "use", root, &evidence, None);
        let assessment = builder.finish(&report());
        let skills = assessment.detector(DetectorId::UnusedSkills).unwrap();
        assert_eq!(skills.candidate_count, 3);
        assert_eq!(skills.used_count, 0);
        assert_eq!(
            skills
                .targets
                .iter()
                .map(|t| t.scope.clone())
                .collect::<Vec<_>>(),
            remaining
        );
    }
}

#[test]
fn unknown_current_availability_cannot_establish_a_finding_or_clean_result() {
    let agent = AgentKind::Pi;
    let mut server = candidate(
        agent,
        ResourceKind::McpServer,
        "lazy",
        ResourceScope::Global,
    );
    server.enabled = EnabledState::Unknown;
    let mut builder = ResourceAssessmentBuilder::default();
    observe_complete_session(&mut builder, agent, "session", None);
    builder.observe_inventory(inventory(agent, vec![server]), None);
    let assessment = builder.finish(&report());
    let servers = assessment.detector(DetectorId::UnusedMcpServers).unwrap();
    assert_eq!(servers.candidate_count, 0);
    assert!(servers.targets.is_empty());
    assert!(servers.unavailable);
}

#[test]
fn disabled_current_tool_does_not_erase_a_recorded_codex_definition() {
    let agent = AgentKind::Codex;
    let mut tool = candidate(
        agent,
        ResourceKind::BuiltInTool,
        "web_search",
        ResourceScope::Global,
    );
    tool.enabled = EnabledState::Disabled;
    let mut builder = ResourceAssessmentBuilder::default();
    let mut session = evidence(agent, "historical");
    set_complete_empty_sources(&mut session);
    session
        .context_sources
        .as_complete_mut()
        .unwrap()
        .tool_definitions = EvidenceValue::Complete(BTreeMap::from([(
        "web_search".into(),
        ToolDefinition {
            tokens: 123,
            invoked: false,
            deferred: false,
        },
    )]));
    builder.observe_session("native", agent, "historical", None, &session, None);
    builder.observe_inventory(inventory(agent, vec![tool]), None);
    let assessment = builder.finish(&report());
    let tools = assessment.detector(DetectorId::UnusedBuiltInTools).unwrap();
    assert_eq!(tools.targets.len(), 1);
    assert!(tools.targets[0].indexed);
    assert_eq!(tools.targets[0].observations, 1);
}

#[test]
fn exact_use_suppresses_one_candidate_across_the_window() {
    let mut builder = ResourceAssessmentBuilder::default();
    builder.observe_inventory(
        inventory(
            AgentKind::Claude,
            vec![candidate(
                AgentKind::Claude,
                ResourceKind::McpServer,
                "docs",
                ResourceScope::Global,
            )],
        ),
        None,
    );
    let mut evidence = evidence(AgentKind::Claude, "used");
    set_complete_empty_sources(&mut evidence);
    evidence.tools.as_complete_mut().unwrap().by_name.insert(
        "mcp__docs__search".into(),
        ToolUse {
            calls: 1,
            class: ToolClass::Mcp,
        },
    );
    builder.observe_session("native", AgentKind::Claude, "used", None, &evidence, None);

    let assessment = builder.finish(&report());
    let detector = assessment.detector(DetectorId::UnusedMcpServers).unwrap();
    assert_eq!(detector.candidate_count, 1);
    assert_eq!(detector.used_count, 1);
    assert!(detector.targets.is_empty());
}

#[test]
fn cursor_formats_share_uses_and_inventory() {
    let mut builder = ResourceAssessmentBuilder::default();
    let mut resource = candidate(
        AgentKind::Cursor,
        ResourceKind::McpServer,
        "docs",
        ResourceScope::Global,
    );
    resource.definition_tokens = Some(100);
    for source_format in [
        SourceFormat::CursorCliAgentJsonl,
        SourceFormat::CursorIdeComposer,
    ] {
        builder.observe_inventory_for_source(
            inventory(AgentKind::Cursor, vec![resource.clone()]),
            None,
            source_format,
        );
        let mut session = evidence(AgentKind::Cursor, "cursor-format");
        session.capabilities.source_format = source_format;
        set_complete_empty_sources(&mut session);
        if source_format == SourceFormat::CursorIdeComposer {
            session.tools.as_complete_mut().unwrap().by_name.insert(
                "docs_search".into(),
                ToolUse {
                    calls: 1,
                    class: ToolClass::Mcp,
                },
            );
        }
        builder.observe_session(
            "native",
            AgentKind::Cursor,
            "cursor-format",
            None,
            &session,
            None,
        );
    }
    let assessment = builder.finish(&report());
    let detector = assessment.detector(DetectorId::UnusedMcpServers).unwrap();
    assert_eq!(detector.candidate_count, 1);
    assert_eq!(detector.used_count, 1);
    assert!(detector.targets.is_empty());
    for (first, second) in [
        (
            SourceFormat::CopilotCliJsonl,
            SourceFormat::CopilotIdeChatJson,
        ),
        (SourceFormat::KiroSessionJson, SourceFormat::KiroCliV3Bundle),
        (
            SourceFormat::ClineSessionJson,
            SourceFormat::ClineMessagesContractV1,
        ),
        (
            SourceFormat::AntigravityBrainJsonl,
            SourceFormat::AntigravitySqlite,
        ),
        (
            SourceFormat::WindsurfWorkspaceJson,
            SourceFormat::DevinLocalSqlite,
        ),
    ] {
        assert_eq!(source_key(first), source_key(second));
    }
}

#[test]
fn v1_target_source_format_does_not_depend_on_insert_order() {
    for formats in [
        [SourceFormat::OpenCodeJsonl, SourceFormat::OpenCodeSqliteV1],
        [SourceFormat::OpenCodeSqliteV1, SourceFormat::OpenCodeJsonl],
    ] {
        let mut builder = ResourceAssessmentBuilder::default();
        for format in formats {
            builder.observe_inventory_for_source(
                inventory(
                    AgentKind::OpenCode,
                    vec![candidate(
                        AgentKind::OpenCode,
                        ResourceKind::McpServer,
                        "docs",
                        ResourceScope::Global,
                    )],
                ),
                None,
                format,
            );
            let mut session = evidence(AgentKind::OpenCode, "v1-unused");
            set_complete_empty_sources(&mut session);
            session.capabilities.source_format = format;
            builder.observe_session(
                "native",
                AgentKind::OpenCode,
                "v1-unused",
                None,
                &session,
                None,
            );
        }
        let assessment = builder.finish(&report());
        let targets = &assessment
            .detector(DetectorId::UnusedMcpServers)
            .unwrap()
            .targets;
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].source_format, SourceFormat::OpenCodeJsonl);
    }
}

#[test]
fn opencode_jsonl_and_sqlite_v1_share_mcp_candidate_identity() {
    let mut builder = ResourceAssessmentBuilder::default();
    let mcp = candidate(
        AgentKind::OpenCode,
        ResourceKind::McpServer,
        "docs",
        ResourceScope::Global,
    );
    // Both V1 sources expose the same current inventory authority.
    builder.observe_inventory_for_source(
        inventory(AgentKind::OpenCode, vec![mcp.clone()]),
        None,
        SourceFormat::OpenCodeJsonl,
    );
    builder.observe_inventory_for_source(
        inventory(AgentKind::OpenCode, vec![mcp.clone()]),
        None,
        SourceFormat::OpenCodeSqliteV1,
    );
    let state = builder.candidates.values().next().unwrap();
    assert_eq!(state.source_format, SourceFormat::OpenCodeJsonl);
    assert_eq!(state.resource.provenance, mcp.provenance);
    assert_ne!(
        source_key(SourceFormat::OpenCodeSqliteV2),
        source_key(SourceFormat::OpenCodeV2SessionExport)
    );

    let mut session = evidence(AgentKind::OpenCode, "sqlite-use");
    session.capabilities.source_format = SourceFormat::OpenCodeSqliteV1;
    set_complete_empty_sources(&mut session);
    session.tools.as_complete_mut().unwrap().by_name.insert(
        "docs_search".into(),
        ToolUse {
            calls: 1,
            class: ToolClass::Unclassified,
        },
    );
    builder.observe_session(
        "native",
        AgentKind::OpenCode,
        "sqlite-use",
        None,
        &session,
        None,
    );

    let assessment = builder.finish(&report());
    let detector = assessment.detector(DetectorId::UnusedMcpServers).unwrap();
    assert_eq!(detector.candidate_count, 1);
    assert_eq!(detector.used_count, 1);
    assert_eq!(detector.unused_count, 0);
    assert!(detector.targets.is_empty());
}

#[test]
fn project_use_does_not_suppress_the_same_name_in_another_repository() {
    let temporary = tempfile::tempdir().unwrap();
    let project_a = temporary.path().join("a");
    let project_b = temporary.path().join("b");
    let mut builder = ResourceAssessmentBuilder::default();
    for project in [&project_a, &project_b] {
        builder.observe_inventory(
            inventory(
                AgentKind::OpenCode,
                vec![candidate(
                    AgentKind::OpenCode,
                    ResourceKind::Skill,
                    "review",
                    ResourceScope::Project,
                )],
            ),
            Some(project),
        );
    }
    let mut evidence = evidence(AgentKind::OpenCode, "used");
    set_complete_empty_sources(&mut evidence);
    evidence.tools.as_complete_mut().unwrap().by_name.insert(
        "review".into(),
        ToolUse {
            calls: 1,
            class: ToolClass::Skill,
        },
    );
    builder.observe_session(
        "native",
        AgentKind::OpenCode,
        "used",
        Some(&project_a),
        &evidence,
        None,
    );
    observe_complete_session(
        &mut builder,
        AgentKind::OpenCode,
        "unused",
        Some(&project_b),
    );

    let assessment = builder.finish(&report());
    let detector = assessment.detector(DetectorId::UnusedSkills).unwrap();
    assert_eq!(detector.candidate_count, 2);
    assert_eq!(detector.used_count, 1);
    assert_eq!(detector.targets.len(), 1);
    assert_eq!(
        detector.targets[0].scope,
        ResourceAssessmentScope::Project(project_b)
    );
}

#[test]
fn project_candidate_takes_precedence_over_the_same_global_name() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let mut builder = ResourceAssessmentBuilder::default();
    builder.observe_inventory(
        inventory(
            AgentKind::OpenCode,
            vec![
                candidate(
                    AgentKind::OpenCode,
                    ResourceKind::Skill,
                    "review",
                    ResourceScope::Global,
                ),
                candidate(
                    AgentKind::OpenCode,
                    ResourceKind::Skill,
                    "review",
                    ResourceScope::Project,
                ),
            ],
        ),
        Some(&project),
    );
    let mut evidence = evidence(AgentKind::OpenCode, "used");
    set_complete_empty_sources(&mut evidence);
    evidence.tools.as_complete_mut().unwrap().by_name.insert(
        "review".into(),
        ToolUse {
            calls: 1,
            class: ToolClass::Skill,
        },
    );
    builder.observe_session(
        "native",
        AgentKind::OpenCode,
        "used",
        Some(&project),
        &evidence,
        None,
    );

    let assessment = builder.finish(&report());
    let detector = assessment.detector(DetectorId::UnusedSkills).unwrap();
    assert_eq!(detector.used_count, 1);
    assert_eq!(detector.targets.len(), 1);
    assert_eq!(detector.targets[0].scope, ResourceAssessmentScope::Global);
}

#[test]
fn provider_mcp_prefixes_suppress_only_the_matching_server() {
    for (agent, tool) in [
        (AgentKind::Claude, "mcp__docs__search"),
        (AgentKind::Codex, "mcp__docs__search"),
        (AgentKind::OpenCode, "docs_search"),
        (AgentKind::Pi, "mcp_docs_search"),
    ] {
        let mut builder = ResourceAssessmentBuilder::default();
        builder.observe_inventory(
            inventory(
                agent,
                vec![
                    candidate(
                        agent,
                        ResourceKind::McpServer,
                        "docs",
                        ResourceScope::Global,
                    ),
                    candidate(
                        agent,
                        ResourceKind::McpServer,
                        "other",
                        ResourceScope::Global,
                    ),
                ],
            ),
            None,
        );
        let mut evidence = evidence(agent, "used");
        set_complete_empty_sources(&mut evidence);
        evidence.tools.as_complete_mut().unwrap().by_name.insert(
            tool.into(),
            ToolUse {
                calls: 1,
                class: if matches!(agent, AgentKind::Claude | AgentKind::Codex) {
                    ToolClass::Mcp
                } else {
                    ToolClass::Unclassified
                },
            },
        );
        builder.observe_session("native", agent, "used", None, &evidence, None);
        let assessment = builder.finish(&report());
        let detector = assessment.detector(DetectorId::UnusedMcpServers).unwrap();
        assert_eq!(detector.used_count, 1, "{agent:?}");
        assert_eq!(detector.targets[0].canonical_name, "other");
    }
}

#[test]
fn missing_calls_block_only_possible_unused_targets() {
    let agent = AgentKind::Codex;
    let a = Path::new("/synthetic/a");
    let b = Path::new("/synthetic/b");
    for tools in [
        EvidenceValue::Unsupported,
        EvidenceValue::Partial {
            observed: ToolEvidence {
                by_name: BTreeMap::new(),
            },
            reason: antiburn_local::analysis::CoverageReason::CapExceeded,
        },
    ] {
        let mut builder = ResourceAssessmentBuilder::default();
        let mut session = evidence(agent, "partial");
        set_complete_empty_sources(&mut session);
        session.tools = tools;
        builder.observe_session("native", agent, "partial", Some(a), &session, None);
        observe_complete_session(&mut builder, agent, "complete", Some(b));
        builder.observe_inventory(
            inventory(
                agent,
                vec![
                    candidate(
                        agent,
                        ResourceKind::BuiltInTool,
                        "web_search",
                        ResourceScope::Global,
                    ),
                    candidate(
                        agent,
                        ResourceKind::McpServer,
                        "docs",
                        ResourceScope::Global,
                    ),
                ],
            ),
            None,
        );
        for root in [a, b] {
            builder.observe_inventory(
                inventory(
                    agent,
                    vec![candidate(
                        agent,
                        ResourceKind::Skill,
                        "review",
                        ResourceScope::Project,
                    )],
                ),
                Some(root),
            );
        }
        let assessment = builder.finish(&report_with_tokens(1000));
        for id in [DetectorId::UnusedBuiltInTools, DetectorId::UnusedMcpServers] {
            let detector = assessment.detector(id).unwrap();
            assert_eq!(detector.candidate_count, 1);
            assert!(detector.unavailable);
            assert!(detector.targets.is_empty());
            assert_eq!(detector.estimated_token_burn_basis_points, None);
        }
        let skills = assessment.detector(DetectorId::UnusedSkills).unwrap();
        assert_eq!(skills.targets.len(), 1);
        assert_eq!(
            skills.targets[0].scope,
            ResourceAssessmentScope::Project(b.into())
        );
    }
}

#[test]
fn partial_positive_evidence_suppresses_but_blocks_clean() {
    let mut builder = ResourceAssessmentBuilder::default();
    builder.observe_inventory(
        inventory(
            AgentKind::Codex,
            vec![candidate(
                AgentKind::Codex,
                ResourceKind::BuiltInTool,
                "exec",
                ResourceScope::Global,
            )],
        ),
        None,
    );
    let mut evidence = evidence(AgentKind::Codex, "partial");
    set_complete_empty_sources(&mut evidence);
    evidence.tools = EvidenceValue::Partial {
        observed: ToolEvidence {
            by_name: BTreeMap::from([(
                "functions.exec".into(),
                ToolUse {
                    calls: 1,
                    class: ToolClass::Unclassified,
                },
            )]),
        },
        reason: antiburn_local::analysis::CoverageReason::CapExceeded,
    };
    builder.observe_session("native", AgentKind::Codex, "partial", None, &evidence, None);

    let assessment = builder.finish(&report());
    let detector = assessment.detector(DetectorId::UnusedBuiltInTools).unwrap();
    assert!(detector.targets.is_empty());
    assert!(!detector.clean);
    assert!(detector.unavailable);
}

#[test]
fn detector_ineligible_positive_use_suppresses_inventory_candidate() {
    let mut builder = ResourceAssessmentBuilder::default();
    builder.observe_inventory(
        inventory(
            AgentKind::Codex,
            vec![candidate(
                AgentKind::Codex,
                ResourceKind::BuiltInTool,
                "web_search",
                ResourceScope::Global,
            )],
        ),
        None,
    );
    let mut evidence = evidence(AgentKind::Codex, "unsupported");
    evidence.tools = EvidenceValue::Partial {
        observed: ToolEvidence {
            by_name: BTreeMap::from([(
                "functions.web_search".into(),
                ToolUse {
                    calls: 1,
                    class: ToolClass::Unclassified,
                },
            )]),
        },
        reason: antiburn_local::analysis::CoverageReason::CapExceeded,
    };
    evidence.context_sources = EvidenceValue::Unsupported;
    builder.observe_positive_uses(
        "native",
        AgentKind::Codex,
        "unsupported",
        None,
        &evidence,
        None,
    );

    let assessment = builder.finish(&report());
    let detector = assessment.detector(DetectorId::UnusedBuiltInTools).unwrap();
    assert_eq!(detector.used_count, 1);
    assert!(detector.targets.is_empty());
    assert!(!detector.clean);
    assert!(detector.unavailable);
}

#[test]
fn indexed_definitions_create_one_target_with_bounded_samples() {
    let mut builder = ResourceAssessmentBuilder::default();
    builder.observe_inventory(inventory(AgentKind::Claude, Vec::new()), None);
    for index in 0..5 {
        let mut evidence = evidence(AgentKind::Claude, &format!("session-{index}"));
        set_complete_empty_sources(&mut evidence);
        evidence
            .context_sources
            .as_complete_mut()
            .unwrap()
            .tool_definitions = EvidenceValue::Complete(BTreeMap::from([(
            "WebSearch".into(),
            ToolDefinition {
                tokens: 10,
                invoked: false,
                deferred: false,
            },
        )]));
        builder.observe_session(
            "native",
            AgentKind::Claude,
            &format!("session-{index}"),
            None,
            &evidence,
            None,
        );
    }

    let assessment = builder.finish(&report());
    let detector = assessment.detector(DetectorId::UnusedBuiltInTools).unwrap();
    assert_eq!(detector.targets.len(), 1);
    assert_eq!(detector.targets[0].observations, 5);
    assert_eq!(detector.targets[0].supporting_sessions.len(), 3);
}

#[test]
fn skill_target_and_category_use_the_same_replicated_listing_tokens() {
    let mut builder = ResourceAssessmentBuilder::default();
    observe_complete_session(&mut builder, AgentKind::Claude, "session", None);
    let mut skill = candidate(
        AgentKind::Claude,
        ResourceKind::Skill,
        "review",
        ResourceScope::Global,
    );
    skill.definition_tokens = Some(25);
    builder.observe_inventory(inventory(AgentKind::Claude, vec![skill]), None);
    builder.observe_turn(AgentKind::Claude, None, 0, 100);
    builder.observe_turn(AgentKind::Claude, None, 1, 100);

    let assessment = builder.finish(&report_with_tokens(1_000));
    let detector = assessment.detector(DetectorId::UnusedSkills).unwrap();

    assert_eq!(detector.targets[0].replicated_tokens, Some(50));
    assert_eq!(
        detector.targets[0].estimated_token_burn_basis_points,
        Some(500)
    );
    assert_eq!(detector.replicated_tokens, Some(50));
    assert_eq!(detector.estimated_token_burn_basis_points, Some(500));
    assert_eq!(
        assessment.measured_finding_tokens_by_session(DetectorId::UnusedSkills),
        Some(vec![(0, 25), (1, 25)])
    );
}

#[test]
fn mcp_estimate_requires_measured_indexed_definition_tokens() {
    let make_builder = || {
        let mut builder = ResourceAssessmentBuilder::default();
        observe_complete_session(&mut builder, AgentKind::Claude, "session", None);
        builder.observe_inventory(
            inventory(
                AgentKind::Claude,
                vec![candidate(
                    AgentKind::Claude,
                    ResourceKind::McpServer,
                    "docs",
                    ResourceScope::Global,
                )],
            ),
            None,
        );
        builder
    };
    let report = report_with_tokens(1_000);
    let without_measurement = make_builder().finish(&report);
    assert_eq!(
        without_measurement
            .detector(DetectorId::UnusedMcpServers)
            .unwrap()
            .targets[0]
            .replicated_tokens,
        None
    );

    let mut builder = make_builder();
    let mut token_evidence = SessionTokenBurnEvidence::default();
    token_evidence.mcp_sources = Some(vec![TokenBurnSourceEvidence {
        scope: "claude-code:user".into(),
        name: "docs".into(),
        replicated_tokens: 40,
        invoked: false,
        replicated_cost_usd: None,
    }]);
    builder.observe_resource_estimates(AgentKind::Claude, None, 0, &token_evidence);
    let measured = builder.finish(&report);
    let detector = measured.detector(DetectorId::UnusedMcpServers).unwrap();
    assert_eq!(detector.targets[0].replicated_tokens, Some(40));
    assert_eq!(detector.estimated_token_burn_basis_points, Some(400));
}

#[test]
fn bare_opencode_tool_name_does_not_suppress_same_named_mcp_server() {
    let mut builder = ResourceAssessmentBuilder::default();
    builder.observe_inventory(
        inventory(
            AgentKind::OpenCode,
            vec![candidate(
                AgentKind::OpenCode,
                ResourceKind::McpServer,
                "read",
                ResourceScope::Global,
            )],
        ),
        None,
    );
    let mut session = evidence(AgentKind::OpenCode, "tool-call");
    let EvidenceValue::Complete(tools) = &mut session.tools else {
        panic!("tool evidence must be complete");
    };
    tools.by_name.insert(
        "read".into(),
        ToolUse {
            calls: 1,
            class: ToolClass::Unclassified,
        },
    );
    builder.observe_session(
        "native",
        AgentKind::OpenCode,
        "tool-call",
        None,
        &session,
        None,
    );

    let assessment = builder.finish(&report());
    assert_eq!(
        assessment
            .detector(DetectorId::UnusedMcpServers)
            .unwrap()
            .unused_count,
        1
    );
}

#[test]
fn ambiguous_opencode_and_pi_mcp_tool_names_suppress_all_possible_findings() {
    for (agent, tool_name) in [
        (AgentKind::OpenCode, "foo_bar_search"),
        (AgentKind::Pi, "mcp_foo_bar_search"),
    ] {
        let mut builder = ResourceAssessmentBuilder::default();
        builder.observe_inventory(
            inventory(
                agent,
                vec![
                    candidate(agent, ResourceKind::McpServer, "foo", ResourceScope::Global),
                    candidate(
                        agent,
                        ResourceKind::McpServer,
                        "foo_bar",
                        ResourceScope::Global,
                    ),
                ],
            ),
            None,
        );
        let mut session = evidence(agent, "tool-call");
        session.tools.as_complete_mut().unwrap().by_name.insert(
            tool_name.into(),
            ToolUse {
                calls: 1,
                class: ToolClass::Unclassified,
            },
        );
        builder.observe_session("native", agent, "tool-call", None, &session, None);

        let assessment = builder.finish(&report());
        let detector = assessment.detector(DetectorId::UnusedMcpServers).unwrap();
        assert_eq!(detector.candidate_count, 2);
        assert_eq!(detector.used_count, 0);
        assert_eq!(detector.unused_count, 0);
        assert!(detector.targets.is_empty());
        assert!(!detector.clean);
        assert!(detector.unavailable);
    }
}

#[test]
fn claude_built_in_estimate_uses_measured_session_replication() {
    let mut builder = ResourceAssessmentBuilder::default();
    observe_complete_session(&mut builder, AgentKind::Claude, "session", None);
    builder.observe_inventory(
        inventory(
            AgentKind::Claude,
            vec![candidate(
                AgentKind::Claude,
                ResourceKind::BuiltInTool,
                "WebSearch",
                ResourceScope::Global,
            )],
        ),
        None,
    );
    let mut token_evidence = SessionTokenBurnEvidence::default();
    token_evidence.built_in_tool_sources = Some(vec![TokenBurnSourceEvidence {
        scope: "claude-code:bundled".into(),
        name: "WebSearch".into(),
        replicated_tokens: 75,
        invoked: false,
        replicated_cost_usd: None,
    }]);
    builder.observe_resource_estimates(AgentKind::Claude, None, 0, &token_evidence);

    let assessment = builder.finish(&report_with_tokens(1_000));
    let target = &assessment
        .detector(DetectorId::UnusedBuiltInTools)
        .unwrap()
        .targets[0];
    assert_eq!(target.replicated_tokens, Some(75));
    assert_eq!(target.estimated_token_burn_basis_points, Some(750));
}

#[test]
fn pi_core_built_in_tools_never_create_targets() {
    let mut builder = ResourceAssessmentBuilder::default();
    builder.observe_inventory(
        inventory(
            AgentKind::Pi,
            vec![candidate(
                AgentKind::Pi,
                ResourceKind::BuiltInTool,
                "read",
                ResourceScope::Global,
            )],
        ),
        None,
    );
    let assessment = builder.finish(&report_with_tokens(1_000));
    let detector = assessment.detector(DetectorId::UnusedBuiltInTools).unwrap();
    assert_eq!(detector.candidate_count, 0);
    assert!(detector.targets.is_empty());
}

#[test]
fn ambiguous_skill_suffix_suppresses_candidates() {
    let mut builder = ResourceAssessmentBuilder::default();
    builder.observe_inventory(
        inventory(
            AgentKind::Claude,
            vec![
                candidate(
                    AgentKind::Claude,
                    ResourceKind::Skill,
                    "first:review",
                    ResourceScope::Global,
                ),
                candidate(
                    AgentKind::Claude,
                    ResourceKind::Skill,
                    "second:review",
                    ResourceScope::Global,
                ),
            ],
        ),
        None,
    );
    let mut evidence = evidence(AgentKind::Claude, "ambiguous");
    set_complete_empty_sources(&mut evidence);
    evidence.tools.as_complete_mut().unwrap().by_name.insert(
        "review".into(),
        ToolUse {
            calls: 1,
            class: ToolClass::Skill,
        },
    );
    builder.observe_session(
        "native",
        AgentKind::Claude,
        "ambiguous",
        None,
        &evidence,
        None,
    );

    let assessment = builder.finish(&report());
    let detector = assessment.detector(DetectorId::UnusedSkills).unwrap();
    assert_eq!(detector.used_count, 0);
    assert_eq!(detector.unused_count, 0);
    assert!(detector.targets.is_empty());
    assert!(detector.unavailable);
}

#[test]
fn cursor_and_antigravity_unclassified_calls_match_possible_resources() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");

    for agent in [AgentKind::Cursor, AgentKind::Antigravity] {
        let mut builder = ResourceAssessmentBuilder::default();
        builder.observe_inventory(
            inventory(
                agent,
                vec![
                    candidate(
                        agent,
                        ResourceKind::McpServer,
                        "docs",
                        ResourceScope::Global,
                    ),
                    candidate(
                        agent,
                        ResourceKind::McpServer,
                        "docs",
                        ResourceScope::Project,
                    ),
                    candidate(agent, ResourceKind::McpServer, "foo", ResourceScope::Global),
                    candidate(
                        agent,
                        ResourceKind::McpServer,
                        "foo_bar",
                        ResourceScope::Global,
                    ),
                    candidate(
                        agent,
                        ResourceKind::McpServer,
                        "unused-mcp",
                        ResourceScope::Global,
                    ),
                    candidate(agent, ResourceKind::Skill, "deploy", ResourceScope::Global),
                    candidate(agent, ResourceKind::Skill, "deploy", ResourceScope::Project),
                    candidate(
                        agent,
                        ResourceKind::Skill,
                        "first:review",
                        ResourceScope::Global,
                    ),
                    candidate(
                        agent,
                        ResourceKind::Skill,
                        "second:review",
                        ResourceScope::Global,
                    ),
                    candidate(
                        agent,
                        ResourceKind::Skill,
                        "unused-skill",
                        ResourceScope::Global,
                    ),
                ],
            ),
            Some(&project),
        );
        let evidence = production_resource_evidence(agent);
        let EvidenceValue::Complete(tools) = &evidence.tools else {
            panic!("missing model metadata must not hide recorded {agent:?} tool calls")
        };
        assert!(
            tools
                .by_name
                .values()
                .all(|tool| tool.class == ToolClass::Unclassified),
            "{agent:?}"
        );
        builder.observe_session(
            "native",
            agent,
            "resource-calls",
            Some(&project),
            &evidence,
            None,
        );

        let assessment = builder.finish(&report());
        for (detector, scoped_name, unrelated_name) in [
            (DetectorId::UnusedMcpServers, "docs", "unused-mcp"),
            (DetectorId::UnusedSkills, "deploy", "unused-skill"),
        ] {
            let result = assessment.detector(detector).unwrap();
            assert_eq!(result.candidate_count, 5, "{agent:?} {detector:?}");
            assert_eq!(result.used_count, 1, "{agent:?} {detector:?}");
            assert_eq!(result.unused_count, 2, "{agent:?} {detector:?}");
            assert_eq!(
                result
                    .targets
                    .iter()
                    .map(|target| (target.canonical_name.as_str(), target.scope.clone()))
                    .collect::<Vec<_>>(),
                vec![
                    (scoped_name, ResourceAssessmentScope::Global),
                    (unrelated_name, ResourceAssessmentScope::Global),
                ],
                "{agent:?} {detector:?}"
            );
        }
    }
}

#[test]
fn unrelated_inventory_limit_keeps_a_known_target() {
    let mut builder = ResourceAssessmentBuilder::default();
    observe_complete_session(&mut builder, AgentKind::OpenCode, "session", None);
    builder.observe_inventory(
        ResourceInventory {
            agent: AgentKind::OpenCode,
            resources: vec![candidate(
                AgentKind::OpenCode,
                ResourceKind::Skill,
                "review",
                ResourceScope::Global,
            )],
            issues: vec![InventoryIssue {
                kind: Some(ResourceKind::McpServer),
                scope: ResourceScope::Global,
                reason: crate::agent_config::InventoryIssueReason::UnsupportedShape,
            }],
        },
        None,
    );

    let assessment = builder.finish(&report());
    let skills = assessment.detector(DetectorId::UnusedSkills).unwrap();
    assert_eq!(skills.unused_count, 1);
    assert_eq!(skills.targets[0].canonical_name, "review");
}

#[test]
fn dropped_skill_use_blocks_only_the_affected_agents_skill_findings_and_estimates() {
    let agent = AgentKind::Codex;
    let mut session = evidence(agent, "full");
    set_complete_empty_sources(&mut session);
    let tools = &mut session.tools.as_complete_mut().unwrap().by_name;
    for index in 0..MAX_OBSERVED_USES {
        tools.insert(
            format!("skill-{index}"),
            ToolUse {
                calls: 1,
                class: ToolClass::Skill,
            },
        );
    }
    for include_other_agent in [false, true] {
        let mut builder = ResourceAssessmentBuilder::default();
        builder.observe_session("native", agent, "full", None, &session, None);
        assert_eq!(builder.uses.len(), MAX_OBSERVED_USES);
        let mut overflow = evidence(agent, "overflow");
        set_complete_empty_sources(&mut overflow);
        overflow.tools.as_complete_mut().unwrap().by_name.insert(
            "verify".into(),
            ToolUse {
                calls: 1,
                class: ToolClass::Skill,
            },
        );
        builder.observe_positive_uses("native", agent, "overflow", None, &overflow, None);
        let mut skill = candidate(agent, ResourceKind::Skill, "verify", ResourceScope::Global);
        skill.definition_tokens = Some(90);
        let server = candidate(
            agent,
            ResourceKind::McpServer,
            "docs",
            ResourceScope::Global,
        );
        builder.observe_inventory(inventory(agent, vec![skill, server]), None);
        builder.observe_turn(agent, None, 0, 100);
        if include_other_agent {
            let other = AgentKind::Claude;
            observe_complete_session(&mut builder, other, "other", None);
            let mut skill = candidate(other, ResourceKind::Skill, "verify", ResourceScope::Global);
            skill.definition_tokens = Some(25);
            builder.observe_inventory(inventory(other, vec![skill]), None);
            builder.observe_turn(other, None, 1, 100);
        }

        let assessment = builder.finish(&report_with_tokens(1_000));
        let skills = assessment.detector(DetectorId::UnusedSkills).unwrap();
        assert_eq!(skills.used_count, 0);
        assert_eq!(skills.unavailable, !include_other_agent);
        assert_eq!(skills.targets.len(), usize::from(include_other_agent));
        assert!(
            skills
                .targets
                .iter()
                .all(|target| target.agent == AgentKind::Claude)
        );
        assert_eq!(skills.replicated_tokens, include_other_agent.then_some(25));
        assert_eq!(
            skills.estimated_token_burn_basis_points,
            include_other_agent.then_some(250)
        );
        assert_eq!(
            assessment.measured_finding_tokens_by_session(DetectorId::UnusedSkills),
            include_other_agent.then_some(vec![(1, 25)])
        );
        let servers = assessment.detector(DetectorId::UnusedMcpServers).unwrap();
        assert_eq!(servers.targets.len(), 1);
        assert_eq!(servers.targets[0].canonical_name, "docs");
        let id = DetectorId::UnusedSkills;
        let mut report = report_with_tokens(1_000);
        report.detectors[id.index()].finding = 1;
        report.detector_estimated_token_burn_basis_points[id.index()] = Some(900);
        let payload = crate::dto::ChecksReportPayload::from_reduced_report(
            &crate::insights_report::ReducedReport {
                report,
                resources: assessment,
                evidence_settled: true,
                pending_evidence: 0,
                deferred_evidence: 0,
                enabled_detectors: antiburn_local::insights::DetectorSelection::all(),
            },
        );
        let category = &payload.categories[id.index()];
        assert_eq!(category.finding, u64::from(include_other_agent));
        assert_eq!(category.unavailable, u64::from(!include_other_agent));
        assert_eq!(
            category.estimated_token_burn_basis_points,
            include_other_agent.then_some(250)
        );
        if !include_other_agent {
            assert!(category.agents.is_empty());
            assert_eq!(
                payload.estimated_token_burn_basis_points_by_detector_mask[1 << id.index()],
                None
            );
        }
    }
}

#[test]
fn candidate_retention_is_bounded_per_detector() {
    let mut builder = ResourceAssessmentBuilder::default();
    observe_complete_session(&mut builder, AgentKind::OpenCode, "session", None);
    let resources = (0..600)
        .map(|index| {
            candidate(
                AgentKind::OpenCode,
                ResourceKind::Skill,
                &format!("skill-{index}"),
                ResourceScope::Global,
            )
        })
        .collect::<Vec<_>>();
    builder.observe_inventory(
        inventory(AgentKind::OpenCode, resources[..300].to_vec()),
        None,
    );
    builder.observe_inventory(
        inventory(AgentKind::OpenCode, resources[300..].to_vec()),
        None,
    );

    let assessment = builder.finish(&report());
    let detector = assessment.detector(DetectorId::UnusedSkills).unwrap();
    assert_eq!(detector.candidate_count, 512);
    assert_eq!(detector.targets.len(), 512);
    assert!(detector.truncated);
    assert!(!detector.clean);
}

#[test]
fn measured_resource_session_retention_is_bounded() {
    let mut builder = ResourceAssessmentBuilder::default();
    observe_complete_session(&mut builder, AgentKind::Claude, "session", None);
    builder.observe_inventory(
        inventory(
            AgentKind::Claude,
            vec![candidate(
                AgentKind::Claude,
                ResourceKind::McpServer,
                "docs",
                ResourceScope::Global,
            )],
        ),
        None,
    );
    let mut token_evidence = SessionTokenBurnEvidence::default();
    token_evidence.mcp_sources = Some(vec![TokenBurnSourceEvidence {
        scope: "claude-code:user".into(),
        name: "docs".into(),
        replicated_tokens: 10,
        invoked: false,
        replicated_cost_usd: None,
    }]);
    for session in 0..=MAX_RESOURCE_TURN_GROUPS {
        builder.observe_resource_estimates(AgentKind::Claude, None, session, &token_evidence);
    }

    let assessment = builder.finish(&report_with_tokens(100_000));
    let detector = assessment.detector(DetectorId::UnusedMcpServers).unwrap();
    assert_eq!(detector.targets[0].replicated_tokens, None);
    assert_eq!(detector.estimated_token_burn_basis_points, Some(500));
}

#[test]
fn unsupported_built_ins_cannot_pass_or_retain_a_historical_estimate() {
    let mut builder = ResourceAssessmentBuilder::default();
    builder.observe_inventory(
        inventory(
            AgentKind::Pi,
            vec![candidate(
                AgentKind::Pi,
                ResourceKind::BuiltInTool,
                "read",
                ResourceScope::Global,
            )],
        ),
        None,
    );
    observe_complete_session(&mut builder, AgentKind::Pi, "pi", None);

    let mut prior = evidence(AgentKind::Claude, "prior");
    set_complete_empty_sources(&mut prior);
    prior.eligibility.as_complete_mut().unwrap().assistant_turns = 1;
    prior
        .context_sources
        .as_complete_mut()
        .unwrap()
        .tool_definitions = EvidenceValue::Complete(BTreeMap::from([(
        "WebSearch".into(),
        ToolDefinition {
            tokens: 100,
            invoked: false,
            deferred: false,
        },
    )]));
    let mut accumulator = antiburn_local::insights::EfficiencyReportAccumulator::new();
    accumulator.observe_session(prior);
    let report = accumulator.finish(report().context);
    let index = DetectorId::UnusedBuiltInTools.index();
    let prior_payload = crate::dto::ChecksReportPayload::from_report(&report, true, 0, 0);
    assert_eq!(prior_payload.categories[index].finding, 1);
    assert!(prior_payload.estimated_token_burn_basis_points_by_detector_mask[1 << index].is_some());
    let assessment = builder.finish(&report);
    let payload = crate::dto::ChecksReportPayload::from_reduced_report(
        &crate::insights_report::ReducedReport {
            report,
            resources: assessment,
            evidence_settled: true,
            pending_evidence: 0,
            deferred_evidence: 0,
            enabled_detectors: antiburn_local::insights::DetectorSelection::all(),
        },
    );
    let category = &payload.categories[index];
    assert_eq!(
        (category.finding, category.clean, category.unavailable),
        (0, 0, 1)
    );
    assert!(category.agents.is_empty());
    assert_eq!(category.estimated_token_burn_basis_points, None);
    assert_eq!(
        payload.estimated_token_burn_basis_points_by_detector_mask[1 << index],
        None
    );
}

#[test]
fn complete_scan_and_use_permit_a_clean_result_only_for_applicable_agents() {
    let mut builder = ResourceAssessmentBuilder::default();
    builder.observe_inventory(inventory(AgentKind::Pi, vec![]), None);
    builder.observe_session(
        "native",
        AgentKind::Pi,
        "pi",
        None,
        &evidence(AgentKind::Pi, "pi"),
        None,
    );
    builder.observe_inventory(
        inventory(
            AgentKind::Claude,
            vec![candidate(
                AgentKind::Claude,
                ResourceKind::BuiltInTool,
                "WebSearch",
                ResourceScope::Global,
            )],
        ),
        None,
    );
    let mut evidence = evidence(AgentKind::Claude, "used");
    set_complete_empty_sources(&mut evidence);
    evidence.tools.as_complete_mut().unwrap().by_name.insert(
        "WebSearch".into(),
        ToolUse {
            calls: 1,
            class: ToolClass::Unclassified,
        },
    );
    builder.observe_session("native", AgentKind::Claude, "used", None, &evidence, None);
    let assessment = builder.finish(&report());
    let detector = assessment.detector(DetectorId::UnusedBuiltInTools).unwrap();
    assert_eq!(detector.candidate_count, 1);
    assert_eq!(detector.used_count, 1);
    assert_eq!(
        detector.clean_agents,
        BTreeSet::from([AgentKind::Claude.slug().to_owned()])
    );
    assert_eq!(detector.unused_count, 0);
    assert!(detector.clean);
    assert!(!detector.unavailable);
    let payload = crate::dto::ChecksReportPayload::from_reduced_report(
        &crate::insights_report::ReducedReport {
            report: report(),
            resources: assessment,
            evidence_settled: true,
            pending_evidence: 0,
            deferred_evidence: 0,
            enabled_detectors: antiburn_local::insights::DetectorSelection::all(),
        },
    );
    let index = DetectorId::UnusedBuiltInTools.index();
    assert_eq!(
        payload.categories[index].estimated_token_burn_basis_points,
        Some(0)
    );
    assert_eq!(
        payload.estimated_token_burn_basis_points_by_detector_mask[1 << index],
        Some(0)
    );
}

#[test]
fn a_clean_resource_detector_has_no_fallback_burn_estimate() {
    let mut builder = ResourceAssessmentBuilder::default();
    observe_complete_session(&mut builder, AgentKind::Claude, "clean", None);
    builder.observe_inventory(inventory(AgentKind::Claude, Vec::new()), None);

    let assessment = builder.finish(&report_with_tokens(1_000));
    let detector = assessment.detector(DetectorId::UnusedMcpServers).unwrap();
    assert_eq!(detector.unused_count, 0);
    assert_eq!(detector.estimated_token_burn_basis_points, None);
}

trait CompleteMut<T> {
    fn as_complete_mut(&mut self) -> Option<&mut T>;
}

impl<T> CompleteMut<T> for EvidenceValue<T> {
    fn as_complete_mut(&mut self) -> Option<&mut T> {
        match self {
            EvidenceValue::Complete(value) => Some(value),
            _ => None,
        }
    }
}
