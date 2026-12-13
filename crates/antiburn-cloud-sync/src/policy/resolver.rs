//! Pure eligibility and retry decisions for a source version.

use super::{FolderDecision, PolicySnapshot, RepositoryId, Workspace};
use antiburn_cloud_capture::routing::{
    RecordedGitOrigin, RepositoryActionTarget, RoutingEvidence, SuccessfulWrite,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

const BACKFILL_MILLIS: i64 = 30 * 86_400 * 1_000;

/// A durable grant ID. The store never reuses an ID after revocation.
pub type ApprovalId = i64;

/// One route that can independently qualify an upload.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum ApprovalRule {
    /// An adapter verified that the session owns the recorded working directory.
    OwnedCwd(String),
    /// An adapter verified a successful write and its exact target folder.
    SuccessfulWrite(String),
    /// A verified origin or an exact repository target can match this rule.
    Origin(RepositoryId),
}

/// An active grant for one workspace, one source scope, and one type of evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Approval {
    pub id: ApprovalId,
    pub workspace: Workspace,
    pub source_scope: String,
    pub rule: ApprovalRule,
    pub approved_at_ms: i64,
    /// Reviewed folders that still support the grant.
    pub folders: BTreeSet<String>,
}

/// A timestamp and stable identity for the last proved activity.
///
/// Use a provider event ID or a digest of owned activity for `id`. The queue
/// tracks title changes separately. Distinct events can share the same time.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Activity {
    pub id: String,
    pub unix_millis: i64,
    /// The first source read that contained this exact activity evidence.
    pub first_read_at_ms: i64,
}

impl Activity {
    /// A future-dated event stays unverified on an unchanged reread.
    pub fn verified_at(&self, read_at_ms: i64) -> bool {
        !self.id.is_empty()
            && self.unix_millis <= self.first_read_at_ms
            && self.first_read_at_ms <= read_at_ms
    }
}

/// Exact folder identities for one owned CWD or successful write.
///
/// The adapter orders proved folder identities nearest first. It stops at a
/// checkout or project boundary, even if that folder was not reviewed. It must
/// not use a path prefix alone, follow an alias, or bind a path to its replacement
/// folder. Include proved identities even if they are not reviewed yet, so a
/// saved delivery can respect a later exclusion or child assignment.
/// For a relative write, first resolve the target against the CWD
/// recorded for that write.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FolderEvidence {
    pub folders: Vec<String>,
    /// Verified fetch origin of the exact target checkout, when known.
    pub checkout_origin: Option<RepositoryId>,
}

/// A directory the host must recheck before a saved folder route can send.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct FolderProof {
    pub path: PathBuf,
    pub directory_id: String,
    /// The route stops here if the directory has a Git marker.
    pub checkout_root: bool,
}

/// A live Git checkout that qualifies the source's exact owned CWD.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct LiveOriginProof {
    pub cwd: PathBuf,
    pub checkout: FolderProof,
    pub repository: RepositoryId,
}

impl LiveOriginProof {
    /// Match only the directory names between this CWD and its checkout root.
    /// The caller still checks the saved directory identities and Git origin.
    pub fn includes_path(&self, path: &Path) -> bool {
        super::route_path_is_under(&self.cwd, path)
            && super::route_path_is_under(path, &self.checkout.path)
    }
}

/// Compare paths to enforce an exclusion or restrict historical fallback.
/// A possible spelling match can block a route. It cannot grant access.
pub fn historical_path_is_under(cwd: &Path, folder: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        fn normalize(path: &Path) -> PathBuf {
            let folded = PathBuf::from(path.to_string_lossy().to_lowercase());
            for alias in ["/etc", "/tmp", "/var"] {
                if let Ok(suffix) = folded.strip_prefix(alias) {
                    return Path::new("/private").join(&alias[1..]).join(suffix);
                }
            }
            folded
        }
        let cwd = normalize(cwd);
        let folder = normalize(folder);
        let mut path = cwd.components();
        folder.components().all(|component| {
            path.next().is_some_and(|part| {
                // The file system can treat distinct Unicode spellings as equal.
                part == component
                    || !part.as_os_str().to_string_lossy().is_ascii()
                    || !component.as_os_str().to_string_lossy().is_ascii()
            })
        })
    }
    #[cfg(windows)]
    {
        cwd.starts_with(folder) || super::route_path::windows_path_may_be_under(cwd, folder)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        cwd.starts_with(folder)
    }
}

/// Routing facts the adapter proved for the selected source version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RouteEvidence {
    OwnedCwd(FolderEvidence),
    SuccessfulWrite(FolderEvidence),
    /// A historical checkout association with a verified fetch origin.
    VerifiedCheckoutOrigin(FolderEvidence),
    /// A live checkout with an exact directory identity and current fetch origin.
    LiveCheckoutOrigin {
        folders: Vec<String>,
        proof: LiveOriginProof,
    },
    /// The adapter verified the repository and exact PR link in owned content.
    PullRequest(RepositoryId),
    /// Owned recorded activity names this exact repository.
    RepositoryActivity(RepositoryId),
    /// A bounded Pi call and result verified the same checkout and fetch URL.
    PiOrigin(FolderEvidence, RecordedGitOrigin),
    /// A bounded Pi call and result proved the requested repository target.
    PiRepositoryAction(RepositoryId, RepositoryActionTarget),
    /// A bounded Pi call and result proved the exact file target named by the tool.
    PiWrite(FolderEvidence, SuccessfulWrite),
}

impl RouteEvidence {
    /// A live origin can qualify within the controlling folder's workspace.
    /// An exclusion or blocked folder prevents that origin match.
    pub(crate) fn live_origin<'a>(
        &self,
        policy: &'a PolicySnapshot,
    ) -> Option<(&LiveOriginProof, Option<&'a Workspace>)> {
        let Self::LiveCheckoutOrigin { folders, proof } = self else {
            return None;
        };
        let workspace = match folders.iter().find_map(|id| policy.choices.get(id)) {
            Some(folder) => match &folder.decision {
                FolderDecision::Approved { workspace, .. } => Some(workspace),
                _ => return None,
            },
            None => None,
        };
        Some((proof, workspace))
    }

    pub(crate) fn matches_pi(&self, read: &RoutingEvidence) -> bool {
        match self {
            Self::PiOrigin(_, origin) => read.git_origin.as_ref() == Some(origin),
            Self::PiRepositoryAction(_, action) => read.repository_actions.contains(action),
            _ => false,
        }
    }
}

/// A bounded reading of the exact source version under one provider-store scope.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceEvidence {
    pub source_scope: String,
    /// Unix milliseconds when the adapter read this source version.
    pub read_at_ms: i64,
    pub activity: Option<Activity>,
    pub routes: Vec<RouteEvidence>,
    /// False if a bounds, access, or validation failure leaves the facts incomplete.
    pub routes_complete: bool,
}

/// The workspace resolver reports either all matching destinations or a gap.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Routing {
    /// One delivery per workspace, with every independently qualifying grant.
    Matched(BTreeMap<Workspace, BTreeSet<ApprovalId>>),
    IncompleteEvidence,
    UnknownActivity,
}

/// Resolve a source version against each active approval's own date window.
///
/// A more specific reviewed folder controls a path. No-route and outside-window
/// sources return an empty map. The caller rechecks pinned evidence before
/// export and saves the qualifying grant IDs before dispatch.
pub fn resolve(policy: &PolicySnapshot, source: &SourceEvidence) -> Routing {
    let mut destinations: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    let mut approvals = policy
        .approvals
        .iter()
        .filter(|approval| approval.source_scope == source.source_scope)
        .peekable();
    if approvals.peek().is_none() {
        return Routing::Matched(destinations);
    }
    if !source.routes_complete {
        return Routing::IncompleteEvidence;
    }
    let mut rules = BTreeSet::new();
    for evidence in &source.routes {
        match evidence {
            RouteEvidence::PiOrigin(_, origin) if origin.recorded_cwd.is_none() => continue,
            RouteEvidence::PiWrite(_, write) if write.recorded_target.is_none() => continue,
            RouteEvidence::OwnedCwd(path)
            | RouteEvidence::SuccessfulWrite(path)
            | RouteEvidence::VerifiedCheckoutOrigin(path)
            | RouteEvidence::PiWrite(path, _) => {
                let reviewed = path.folders.iter().find_map(|id| policy.choices.get(id));
                let workspace = match reviewed {
                    Some(folder) => match &folder.decision {
                        FolderDecision::Approved { workspace, .. } => {
                            match evidence {
                                RouteEvidence::OwnedCwd(_) => {
                                    rules.insert((
                                        ApprovalRule::OwnedCwd(folder.id.clone()),
                                        Some(workspace),
                                    ));
                                }
                                RouteEvidence::SuccessfulWrite(_) | RouteEvidence::PiWrite(..) => {
                                    rules.insert((
                                        ApprovalRule::SuccessfulWrite(folder.id.clone()),
                                        Some(workspace),
                                    ));
                                }
                                _ => {}
                            }
                            Some(workspace)
                        }
                        _ => continue,
                    },
                    None => None,
                };
                if let Some(origin) = &path.checkout_origin {
                    rules.insert((ApprovalRule::Origin(origin.clone()), workspace));
                }
            }
            RouteEvidence::PiOrigin(path, _) => {
                let mut choices = path.folders.iter().filter_map(|id| policy.choices.get(id));
                let workspace = match choices.next().map(|choice| &choice.decision) {
                    None => None,
                    Some(FolderDecision::Approved { workspace, .. })
                        if choices.all(|choice| {
                            matches!(&choice.decision,
                                FolderDecision::Approved { workspace: other, .. } if other == workspace)
                        }) =>
                    {
                        Some(workspace)
                    }
                    _ => continue,
                };
                if let Some(origin) = &path.checkout_origin {
                    rules.insert((ApprovalRule::Origin(origin.clone()), workspace));
                }
            }
            RouteEvidence::LiveCheckoutOrigin { .. } => {
                if let Some((proof, workspace)) = evidence.live_origin(policy) {
                    rules.insert((ApprovalRule::Origin(proof.repository.clone()), workspace));
                }
            }
            RouteEvidence::PullRequest(repo)
            | RouteEvidence::RepositoryActivity(repo)
            | RouteEvidence::PiRepositoryAction(repo, _) => {
                rules.insert((ApprovalRule::Origin(repo.clone()), None));
            }
        }
    }

    for approval in approvals {
        if !rules.contains(&(approval.rule.clone(), None))
            && !rules.contains(&(approval.rule.clone(), Some(&approval.workspace)))
        {
            continue;
        }
        let Some(activity) = source
            .activity
            .as_ref()
            .filter(|a| a.verified_at(source.read_at_ms))
        else {
            return Routing::UnknownActivity;
        };
        // Verified activity at or before approval is backfill. Verified activity
        // after approval is ongoing even if the source stayed offline for weeks.
        if activity.unix_millis >= approval.approved_at_ms.saturating_sub(BACKFILL_MILLIS) {
            destinations
                .entry(approval.workspace.clone())
                .or_default()
                .insert(approval.id);
        }
    }
    Routing::Matched(destinations)
}

/// Whether saved work may emit content. A revoked job only reconciles the old ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetryPermission {
    Send,
    Paused,
    Revoked,
}

/// Reuse only a surviving saved grant whose saved evidence still matches current
/// folder precedence for the exact scope and destination.
///
/// `access_available` means the host has current access for this exact workspace
/// and provider scope and device uploads are enabled. If membership changes or
/// access is temporarily lost it must be false. Access recovery does not change
/// the saved grant IDs. Grant replacement cannot revive an old capture.
pub fn retry_permission(
    policy: &PolicySnapshot,
    workspace: &Workspace,
    evidence: &SourceEvidence,
    saved: &BTreeSet<ApprovalId>,
    access_available: bool,
) -> RetryPermission {
    let Routing::Matched(current) = resolve(policy, evidence) else {
        return RetryPermission::Revoked;
    };
    if !current
        .get(workspace)
        .is_some_and(|ids| !saved.is_disjoint(ids))
    {
        return RetryPermission::Revoked;
    }
    if access_available {
        RetryPermission::Send
    } else {
        RetryPermission::Paused
    }
}
