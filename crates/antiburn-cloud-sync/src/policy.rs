//! Dated Cloud approvals, workspace resolution, and sync progress.
//!
//! The host verifies account and source access. Provider adapters verify that
//! evidence belongs to the exact source version. The policy does not read
//! sources, look up Git configuration, or make network requests.

mod progress;
mod resolver;
mod store;

pub use progress::{
    BytesLeft, Coverage, CoverageGap, DeliveryProgress, SyncProgress, TransferBytes,
};
pub use resolver::{
    Activity, Approval, ApprovalId, ApprovalRule, FolderEvidence, RetryPermission, RouteEvidence,
    Routing, SourceEvidence, resolve, retry_permission,
};
pub use store::{
    CoverageScan, LegacyChoice, ObservationFence, PolicyError, PolicySnapshot, PolicyStore,
    SaveAuthority,
};

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The account and Cloud endpoints that own the folder policy.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct PolicyOwner {
    pub resource: String,
    pub issuer: String,
    pub account_id: String,
}

/// An exact destination in this account. Personal has no membership generation.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Workspace {
    pub owner: PolicyOwner,
    pub id: String,
    pub membership_generation: Option<String>,
}

/// A complete canonical repository identity supplied by the evidence verifier.
///
/// The verifier preserves authority and the full repository path. It includes
/// transport when equivalence across protocols is not established. A display
/// label, upstream remote, or repository name alone is not an identity.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct RepositoryId(pub String);

/// The effective choice for one reviewed folder. The host supplies stable
/// identities that change when the folder at a path is replaced.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FolderChoice {
    pub id: String,
    pub parent: Option<String>,
    pub decision: FolderDecision,
}

/// A saved choice and its effective destination, if any.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum FolderDecision {
    /// A confirmed effective assignment. Inheritance applies only to this reviewed folder.
    Approved {
        workspace: Workspace,
        source_scopes: BTreeSet<String>,
        inherited: bool,
        routes: FolderRoutes,
    },
    /// The user chose to keep this folder local.
    Excluded,
    /// The user could not confirm this assignment. It grants no routes.
    Blocked { workspace: Workspace },
    /// An older choice whose date or exact scope could not be verified.
    NeedsReview { workspace: Workspace },
    /// The old policy saved more than one choice for this folder.
    ///
    /// Only independently proved CWD grants can remain active for saved retries.
    LegacyConflict {
        assignments: Vec<LegacyAssignment>,
        was_excluded: bool,
    },
}

/// One of the original choices shown when a legacy folder needs review.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct LegacyAssignment {
    pub workspace: Workspace,
    pub source_scopes: BTreeSet<String>,
}

/// The evidence a folder assignment can authorize.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum FolderRoutes {
    /// Migration can preserve a legacy grant with owned CWD evidence only.
    CwdOnly,
    /// New consent includes owned CWDs, successful writes, and the verified fetch origin.
    Full { origin: Option<RepositoryId> },
}
