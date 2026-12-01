//! Rank discovered paths with cached session activity. This does not check access.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// Keep Git's order for paths with no indexed activity.
pub(super) fn rank_worktrees<T: AsRef<str>>(paths: &mut [T], recent_cwds: &[String]) {
    if recent_cwds.is_empty() {
        return;
    }
    let ranks = worktree_ranks(paths.iter().map(AsRef::as_ref), recent_cwds);
    paths.sort_by_key(|path| {
        ranks
            .get(Path::new(path.as_ref()))
            .copied()
            .unwrap_or(usize::MAX)
    });
}

/// Match a session directory to its nearest known checkout. Keep the first
/// match when several sessions point to the same checkout.
fn worktree_ranks<'path, 'recent>(
    paths: impl IntoIterator<Item = &'path str>,
    recent_cwds: &'recent [String],
) -> BTreeMap<&'recent Path, usize> {
    let roots: BTreeSet<_> = paths.into_iter().map(Path::new).collect();
    let mut ranks = BTreeMap::new();
    for (rank, cwd) in recent_cwds.iter().enumerate() {
        if let Some(root) = Path::new(cwd)
            .ancestors()
            .find(|ancestor| roots.contains(ancestor))
        {
            ranks.entry(root).or_insert(rank);
        }
    }
    ranks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_nearest_checkout_by_latest_session_in_its_subdirectories() {
        let paths = ["/repo", "/repo/linked", "/repo-other", "/unseen"];
        let recent = [
            "/repo/linked/src",
            "/repo-other/tests",
            "/repo/linked/docs",
            "/repo-other-unknown",
            "/repo/src",
        ]
        .map(String::from);
        let ranks = worktree_ranks(paths, &recent);
        assert_eq!(ranks.get(Path::new("/repo/linked")), Some(&0));
        assert_eq!(ranks.get(Path::new("/repo-other")), Some(&1));
        assert_eq!(ranks.get(Path::new("/repo")), Some(&4));
        assert!(!ranks.contains_key(Path::new("/unseen")));
    }
}
