//! Validate a folder editor save against the native catalog.

use super::{
    super::folder_catalog::{Folder, FolderAccess},
    SavedEditor,
};
use antiburn_cloud_sync::policy::{
    FolderChoice, FolderDecision, FolderRoutes, PolicySnapshot, RepositoryId, SaveAuthority,
    Workspace, route_paths_equal,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const MAX_CHOICES: usize = 100;
const MAX_REVIEWED_FOLDERS: usize = 512;

/// Choose the same row in the editor and in the worker. An exclusion wins.
/// Prefer the oldest approval when equivalent rows have different cutoffs.
fn preferred<'a>(
    policy: &PolicySnapshot,
    choices: impl Iterator<Item = &'a FolderChoice>,
) -> Option<&'a FolderChoice> {
    choices.min_by_key(|choice| {
        let approved = policy
            .approvals
            .iter()
            .filter(|approval| approval.folders.contains(&choice.id))
            .map(|approval| approval.approved_at_ms)
            .min();
        (
            choice.decision != FolderDecision::Excluded,
            approved.unwrap_or(i64::MAX),
            &choice.id,
        )
    })
}

/// Match only policy choices. A suggestion or an editor draft grants no access.
pub(super) fn choice_at<'a>(
    saved: &SavedEditor,
    policy: &'a PolicySnapshot,
    path: &Path,
) -> Result<Option<&'a FolderChoice>, ()> {
    let mut choices = saved.folders.iter().filter_map(|(id, folder)| {
        route_paths_equal(path, &folder.path)
            .then(|| policy.choices.get(id))
            .flatten()
    });
    let Some(first) = choices.next() else {
        return Ok(None);
    };
    let Some(second) = choices.next() else {
        return Ok(Some(first));
    };
    let mut choices = [first, second].into_iter().chain(choices);
    let selected = preferred(policy, choices.clone()).expect("two saved choices");
    if selected.decision != FolderDecision::Excluded
        && choices.any(|choice| choice.decision != selected.decision)
    {
        return Err(());
    }
    Ok(Some(selected))
}

/// Project duplicate legacy rows into one editor choice. Keep the durable
/// policy, approval dates and revision intact until the user submits an edit.
pub(super) fn restore(policy: &mut PolicySnapshot, saved: &mut SavedEditor) {
    let mut groups: Vec<Vec<String>> = Vec::new();
    for (id, folder) in &saved.folders {
        if let Some(group) = groups
            .iter_mut()
            .find(|group| route_paths_equal(&saved.folders[&group[0]].path, &folder.path))
        {
            group.push(id.clone());
        } else {
            groups.push(vec![id.clone()]);
        }
    }
    for group in groups.into_iter().filter(|group| group.len() > 1) {
        let selected = preferred(policy, group.iter().filter_map(|id| policy.choices.get(id)));
        let keep = selected.map_or(&group[0], |choice| &choice.id).clone();
        let conflict = choice_at(saved, policy, &saved.folders[&keep].path).is_err();
        if conflict
            && let Some(choice) = policy.choices.get_mut(&keep)
            && let FolderDecision::Approved { workspace, .. } = &choice.decision
        {
            choice.decision = FolderDecision::Blocked {
                workspace: workspace.clone(),
            };
        }
        let selection = &mut saved.selection;
        for id in group.iter().filter(|id| **id != keep) {
            saved.folders.remove(id);
            policy.choices.remove(id);
            selection.roots.retain(|root| &root.folder_id != id);
            selection.assignments.remove(id);
            selection.excluded_ids.remove(id);
            if selection.reviewed_ids.remove(id) {
                selection.reviewed_ids.insert(keep.clone());
            }
        }
        if policy
            .choices
            .get(&keep)
            .is_some_and(|choice| choice.decision == FolderDecision::Excluded)
        {
            selection.excluded_ids.insert(keep);
        }
    }
}

/// The renderer sends IDs and a saved revision. Filesystem locators and
/// workspace authority come from the desktop.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Confirmation {
    pub(super) expected_revision: String,
    pub(super) mode: Mode,
    pub(super) selection: Selection,
    pub(super) assignments: Vec<Assignment>,
    pub(super) approve_folder_ids: Vec<String>,
    #[serde(default)]
    pub(super) replaced_checkout_approvals: BTreeMap<String, String>,
}

impl Confirmation {
    /// Revoke an old checkout only if the new approval covers the same verified fetch origin.
    pub(super) fn replacement_origins_match(
        &self,
        previous: &PolicySnapshot,
        origins: &BTreeMap<String, RepositoryId>,
    ) -> bool {
        self.replaced_checkout_approvals
            .iter()
            .all(|(old, replacement)| {
                let Some(FolderDecision::Approved {
                    routes: FolderRoutes::Full { origin: saved },
                    ..
                }) = previous.choices.get(old).map(|choice| &choice.decision)
                else {
                    return false;
                };
                origins.get(old).is_some_and(|origin| {
                    origins.get(replacement) == Some(origin)
                        && saved.as_ref().is_none_or(|saved| origin == saved)
                })
            })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Mode {
    Onboarding,
    Settings,
}

/// Keep explicit root order and the exact set the editor reviewed.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Selection {
    pub(super) roots: Vec<Root>,
    #[serde(default)]
    pub(super) assignments: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) excluded_ids: BTreeSet<String>,
    pub(super) reviewed_ids: BTreeSet<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Root {
    pub(super) folder_id: String,
    pub(super) workspace_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Assignment {
    pub(super) folder_id: String,
    pub(super) workspace_id: String,
    pub(super) assignment: AssignmentKind,
    pub(super) blocked_by: Option<String>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum AssignmentKind {
    Explicit,
    Inherited,
}

/// Recompute membership and workspace choice from native parent IDs, including
/// collapsed descendants. A stale or incomplete request must be reviewed again.
pub(super) fn verify(
    folders: &BTreeMap<String, Folder>,
    request: &Confirmation,
) -> Result<BTreeSet<String>, &'static str> {
    let selection = &request.selection;
    if [
        selection.roots.len(),
        selection.assignments.len(),
        selection.excluded_ids.len(),
        request.assignments.len(),
        request.approve_folder_ids.len(),
        request.replaced_checkout_approvals.len(),
    ]
    .into_iter()
    .any(|count| count > MAX_CHOICES)
        || selection.reviewed_ids.len() > MAX_REVIEWED_FOLDERS
    {
        return Err("Too many folder choices.");
    }
    let roots: BTreeMap<_, _> = selection
        .roots
        .iter()
        .map(|root| (root.folder_id.as_str(), root.workspace_id.as_str()))
        .collect();
    let sent: BTreeMap<_, _> = request
        .assignments
        .iter()
        .map(|assignment| (assignment.folder_id.as_str(), assignment))
        .collect();
    let approvals: BTreeSet<_> = request.approve_folder_ids.iter().cloned().collect();
    if roots.len() != selection.roots.len()
        || sent.len() != request.assignments.len()
        || approvals.len() != request.approve_folder_ids.len()
        || roots
            .keys()
            .copied()
            .chain(selection.excluded_ids.iter().map(String::as_str))
            .chain(selection.assignments.keys().map(String::as_str))
            .chain(sent.keys().copied())
            .any(|id| !selection.reviewed_ids.contains(id) || !folders.contains_key(id))
    {
        return Err("The folder choices changed. Review them before saving.");
    }

    for id in &selection.reviewed_ids {
        let mut ancestry = Vec::new();
        let mut next = Some(id.as_str());
        while let Some(id) = next {
            if ancestry.len() > MAX_CHOICES || ancestry.contains(&id) {
                return Err("The folder hierarchy could not be verified.");
            }
            let folder = folders.get(id).ok_or("The folder list changed.")?;
            ancestry.push(id);
            next = folder.parent_id.as_ref().map(|parent| parent.as_str());
        }
        let root_index = ancestry.iter().position(|id| roots.contains_key(*id));
        let effective = root_index.and_then(|root_index| {
            let relevant = &ancestry[..=root_index];
            if relevant
                .iter()
                .any(|id| selection.excluded_ids.contains(*id))
            {
                return None;
            }
            let workspace = relevant[..root_index]
                .iter()
                .find_map(|id| selection.assignments.get(*id))
                .map(String::as_str)
                .or_else(|| roots.get(relevant[root_index]).copied())?;
            let kind = if root_index == 0 || selection.assignments.contains_key(id) {
                AssignmentKind::Explicit
            } else {
                AssignmentKind::Inherited
            };
            let blocked = ancestry
                .iter()
                .rev()
                .copied()
                .find(|id| folders[*id].access != FolderAccess::Ready);
            Some((workspace, kind, blocked))
        });
        match (effective, sent.get(id.as_str())) {
            (None, None) => {}
            (Some((workspace, kind, blocked)), Some(assignment))
                if workspace == assignment.workspace_id
                    && kind == assignment.assignment
                    && blocked == assignment.blocked_by.as_deref() => {}
            _ => return Err("The folder choices changed. Review them before saving."),
        }
    }
    if approvals.iter().any(|id| {
        sent.get(id.as_str())
            .is_none_or(|assignment| assignment.blocked_by.is_some())
    }) || (matches!(request.mode, Mode::Onboarding) && approvals.is_empty())
    {
        return Err("Choose a folder that is ready to sync.");
    }
    if request
        .replaced_checkout_approvals
        .iter()
        .any(|(old, replacement)| {
            selection.reviewed_ids.contains(old)
                || !folders.contains_key(old)
                || !approvals.contains(replacement)
        })
    {
        return Err("The repository choices changed. Review them before saving.");
    }
    Ok(approvals)
}

#[cfg(test)]
#[path = "tests/selection_tests.rs"]
mod tests;

/// Build decisions for the full reviewed folder set. A blocked or unavailable
/// folder keeps its prior approval only when its destination is unchanged.
pub(super) fn bind(
    request: &Confirmation,
    catalog: &BTreeMap<String, Folder>,
    previous: &PolicySnapshot,
    approve: &BTreeSet<String>,
    workspaces: &BTreeMap<String, Workspace>,
    scopes: &BTreeSet<String>,
    origins: &BTreeMap<String, RepositoryId>,
) -> Result<(BTreeMap<String, FolderChoice>, SaveAuthority), &'static str> {
    let mut choices = BTreeMap::new();
    let mut authority = SaveAuthority::default();
    for assignment in &request.assignments {
        let id = &assignment.folder_id;
        let stored = previous.choices.get(id);
        let same_destination = stored.filter(|choice| match &choice.decision {
            FolderDecision::Approved { workspace, .. } | FolderDecision::Blocked { workspace } => {
                workspace.id == assignment.workspace_id
            }
            _ => false,
        });
        let workspace = workspaces.get(&assignment.workspace_id);
        let inherited = assignment.assignment == AssignmentKind::Inherited;
        let decision = if approve.contains(id) {
            let workspace = workspace.ok_or("This workspace is unavailable.")?.clone();
            let origin = origins.get(id).cloned();
            authority.workspaces.insert(workspace.clone());
            authority
                .folder_scopes
                .extend(scopes.iter().cloned().map(|scope| (id.clone(), scope)));
            if let Some(origin) = &origin {
                authority.origins.insert(id.clone(), origin.clone());
            }
            FolderDecision::Approved {
                workspace,
                source_scopes: scopes.clone(),
                inherited,
                routes: FolderRoutes::Full { origin },
            }
        } else if let Some(previous) = same_destination {
            let mut decision = previous.decision.clone();
            if let FolderDecision::Approved {
                inherited: saved, ..
            } = &mut decision
            {
                *saved = inherited;
            }
            decision
        } else {
            let workspace = workspace.ok_or("This workspace is unavailable.")?.clone();
            FolderDecision::Blocked { workspace }
        };
        let mut parent = catalog[id].parent_id.as_ref();
        while let Some(folder) = parent {
            if request.selection.reviewed_ids.contains(folder.as_str()) {
                break;
            }
            parent = catalog[folder.as_str()].parent_id.as_ref();
        }
        choices.insert(
            id.clone(),
            FolderChoice {
                id: id.clone(),
                parent: parent.map(|id| id.as_str().to_owned()),
                decision,
            },
        );
    }
    for id in &request.selection.excluded_ids {
        choices.insert(
            id.clone(),
            FolderChoice {
                id: id.clone(),
                parent: None,
                decision: FolderDecision::Excluded,
            },
        );
    }
    Ok((choices, authority))
}
