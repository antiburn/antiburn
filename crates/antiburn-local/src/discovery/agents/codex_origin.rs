//! Classify the origin of one Codex thread from its first saved header.

use serde::Deserialize;
use serde_json::value::RawValue;

pub(super) const HEADER_BYTES: u64 = 64 * 1024;

/// Origin proved by a matching Codex session metadata payload.
#[derive(Debug, PartialEq, Eq)]
pub enum CodexRolloutKind {
    TopLevel,
    ClientLabeled,
    Spawned(String),
    Guardian,
    Internal,
    Unverified,
}

impl CodexRolloutKind {
    /// A client label can remain visible locally without admitting upload.
    pub fn is_local_top_level(&self) -> bool {
        matches!(self, Self::TopLevel | Self::ClientLabeled)
    }
}

#[derive(Deserialize)]
struct Header<'a> {
    #[serde(rename = "type")]
    kind: String,
    #[serde(borrow)]
    payload: &'a RawValue,
}

#[derive(Deserialize)]
pub(super) struct Payload {
    pub(super) id: String,
    source: Option<Source>,
    thread_source: Option<String>,
    #[serde(alias = "parentThreadId")]
    parent_thread_id: Option<String>,
    forked_from_id: Option<String>,
    #[serde(default)]
    attached_thread: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Cli,
    #[serde(rename = "vscode")]
    VsCode,
    Exec,
    Mcp,
    Subagent(Subagent),
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Subagent {
    Other(String),
    ThreadSpawn(#[serde(deserialize_with = "object")] Spawn),
    Review,
    Compact,
    MemoryConsolidation,
}

#[derive(Deserialize)]
struct Spawn {
    parent_thread_id: String,
    #[serde(alias = "agent_type", alias = "role")]
    agent_role: Option<String>,
    #[serde(alias = "nickname")]
    agent_nickname: Option<String>,
}

impl Payload {
    pub(super) fn is_fork_or_side_chat(&self) -> bool {
        self.forked_from_id.is_some() || self.attached_thread
    }

    pub(super) fn kind(&self, expected_id: &str) -> CodexRolloutKind {
        use CodexRolloutKind::*;
        if self.id != expected_id || !valid_thread_id(expected_id) {
            return Unverified;
        }
        match (&self.source, self.thread_source.as_deref()) {
            (Some(Source::Subagent(Subagent::Other(name))), None | Some("guardian_review"))
                if name == "guardian" && !self.attached_thread =>
            {
                Guardian
            }
            (Some(Source::Subagent(Subagent::ThreadSpawn(spawn))), None | Some("subagent"))
                if spawn.parent_thread_id != self.id
                    && !self.attached_thread
                    && valid_thread_id(&spawn.parent_thread_id)
                    && self
                        .parent_thread_id
                        .as_ref()
                        .is_none_or(|id| id == &spawn.parent_thread_id) =>
            {
                Spawned(spawn.parent_thread_id.clone())
            }
            (
                Some(Source::Subagent(
                    Subagent::Review | Subagent::Compact | Subagent::MemoryConsolidation,
                )),
                _,
            ) => Internal,
            (
                None | Some(Source::Cli | Source::VsCode | Source::Exec | Source::Mcp),
                None | Some("user"),
            ) if self.parent_thread_id.is_none() => TopLevel,
            (Some(Source::Cli | Source::VsCode), Some("tui_side_chat"))
                if self.attached_thread
                    && self.parent_thread_id.is_none()
                    && self
                        .forked_from_id
                        .as_ref()
                        .is_some_and(|id| id != &self.id && valid_thread_id(id)) =>
            {
                TopLevel
            }
            (Some(Source::Cli | Source::VsCode | Source::Exec | Source::Mcp), Some(label))
                if self.parent_thread_id.is_none()
                    && !self.attached_thread
                    && !matches!(
                        label,
                        "subagent" | "guardian_review" | "memory_consolidation" | "tui_side_chat"
                    ) =>
            {
                ClientLabeled
            }
            _ => Unverified,
        }
    }

    pub(super) fn spawn_labels(self) -> (Option<String>, Option<String>) {
        match self.source {
            Some(Source::Subagent(Subagent::ThreadSpawn(spawn))) => {
                (spawn.agent_role, spawn.agent_nickname)
            }
            _ => (None, None),
        }
    }
}

fn valid_thread_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn object<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    let raw = <&RawValue>::deserialize(deserializer)?.get();
    if !raw.trim_start().starts_with('{') {
        return Err(serde::de::Error::custom("expected Codex object"));
    }
    serde_json::from_str(raw).map_err(serde::de::Error::custom)
}

pub(super) fn first_rollout_payload(line: &str) -> Option<&str> {
    if line.len() as u64 > HEADER_BYTES || !line.trim_start().starts_with('{') {
        return None;
    }
    let header = serde_json::from_str::<Header<'_>>(line).ok()?;
    (header.kind == "session_meta").then_some(header.payload.get())
}

/// Classify a raw, bounded payload. The caller must read it from the first
/// physical `session_meta` record and supply the admitted native thread ID.
pub fn classify_rollout_origin(payload: &str, expected_id: &str) -> CodexRolloutKind {
    if payload.trim_start().starts_with('{')
        && let Ok(payload) = serde_json::from_str::<Payload>(payload)
    {
        return payload.kind(expected_id);
    }
    CodexRolloutKind::Unverified
}

/// Classify one physical record. Return no result without a readable header.
pub fn first_rollout_kind(line: &str, expected_id: &str) -> Option<CodexRolloutKind> {
    first_rollout_payload(line).map(|payload| classify_rollout_origin(payload, expected_id))
}
