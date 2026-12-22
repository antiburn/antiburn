//! Verify a local checkout and read its configured fetch origin. This is local
//! evidence, not proof of remote ownership or permission to upload.

use crate::cloud::repository_origin::RepositoryOrigin;
use std::{
    collections::{BTreeMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[cfg(windows)]
mod windows;

type ConfigDigest = [u8; 32];
type ParsedOrigins = BTreeMap<ConfigDigest, OriginConfig>;
type ParsedOrigin = (ConfigDigest, OriginConfig);
const MAX_CACHED_ORIGINS: usize = 64;

#[derive(Clone, PartialEq, Eq)]
struct OriginConfig {
    origin: Option<RepositoryOrigin>,
    direct_checkout_verified: bool,
}

/// Keep a plain directory separate from a directory whose Git proof failed.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum CheckoutOrigin {
    Plain,
    Verified {
        checkout: PathBuf,
        origin: Option<RepositoryOrigin>,
    },
    UnverifiedGit,
}

impl CheckoutOrigin {
    /// Return the checkout and its optional fetch origin, or `None` when the
    /// path has no verified Git checkout.
    pub(super) fn verified_checkout(self) -> Option<(PathBuf, Option<RepositoryOrigin>)> {
        match self {
            Self::Verified { checkout, origin } => Some((checkout, origin)),
            _ => None,
        }
    }

    /// Route a plain directory or a verified checkout. An unknown Git layout
    /// cannot establish the folder boundary.
    pub(super) fn route(self) -> Result<(Option<PathBuf>, Option<RepositoryOrigin>), ()> {
        match self {
            Self::Plain => Ok((None, None)),
            Self::Verified { checkout, origin } => Ok((Some(checkout), origin)),
            Self::UnverifiedGit => Err(()),
        }
    }
}

/// Reuse only parsed origins within one request. Each lookup verifies the
/// checkout and reads current bounded config bytes, including on a cache hit.
#[derive(Default)]
pub(super) struct CheckoutOriginCache {
    origins: Arc<ParsedOrigins>,
    #[cfg(test)]
    origin_parses: usize,
}

impl CheckoutOriginCache {
    /// Return fresh local checkout evidence without retaining paths, raw config,
    /// or permission to upload in the cache.
    pub(super) async fn lookup(&mut self, cwd: &Path) -> CheckoutOrigin {
        let Some((result, parsed)) = verify::lookup(cwd, Arc::clone(&self.origins)).await else {
            return CheckoutOrigin::UnverifiedGit;
        };
        if let Some((digest, config)) = parsed {
            let origins = Arc::make_mut(&mut self.origins);
            if !origins.contains_key(&digest) {
                if origins.len() == MAX_CACHED_ORIGINS {
                    origins.pop_first();
                }
                #[cfg(test)]
                {
                    self.origin_parses += 1;
                }
            }
            origins.insert(digest, config);
        }
        result
    }
}

/// Inspect only the nearest canonical native checkout. Use a fresh lookup
/// before approval or capture admission when no request cache is available.
pub(super) async fn lookup_checkout_origin(cwd: &Path) -> CheckoutOrigin {
    CheckoutOriginCache::default().lookup(cwd).await
}

/// Only a failed read or a changing snapshot needs a retry.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum CheckoutError {
    Absent,
    Retry,
}

/// Observe the current commit and checkout only at the caller's approved root.
/// Call on new capture with the current exclusions, after verifying the saved
/// folder proof. The caller must check that approval and exclusions still apply
/// before saving the section.
pub(super) async fn capture_section(
    cwd: &Path,
    approved_root: &Path,
    ignored: HashSet<String>,
) -> Result<antiburn_cloud_capture::MetadataSection, CheckoutError> {
    verify::capture_section(cwd, approved_root, Arc::new(ignored)).await
}

/// Keep checkout metadata out of working-folder routes. On Windows a
/// directory can be reached with a different case spelling.
pub(super) fn is_git_metadata_path(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(component, Component::Normal(name)
            if name == ".git" || (cfg!(windows) && name.eq_ignore_ascii_case(".git")))
    })
}

mod verify {
    #[cfg(windows)]
    use super::windows::{directory_identity, open_file};
    use super::*;
    #[cfg(unix)]
    use crate::cloud::folder_catalog::unix_paths;
    use crate::cloud::folder_catalog::{
        FolderAccess,
        access::{AccessPolicy, EntryKind},
    };
    use crate::cloud::is_ignored;
    use antiburn_cloud_capture::{
        MetadataEvidence, MetadataObservation, MetadataProducer, MetadataSection,
    };
    use antiburn_cloud_sync::policy::{route_path_is_under, route_paths_equal};
    use antiburn_local::platform::process::{
        BoundedOutputOptions, BoundedOutputPolicy, bounded_headless_output_with_stdin_and_policy,
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    use std::{
        ffi::OsStr,
        fs::File,
        io::{self, Read},
        time::Duration,
    };
    use tokio::time::{Instant, timeout_at};

    const MAX_DIRECTORY_DEPTH: usize = 128;
    const MAX_PATH_BYTES: usize = 4096;
    const MAX_POINTER_BYTES: usize = 8192;
    const MAX_CONFIG_BYTES: usize = 64 * 1024;
    const MAX_PACKED_REFS_BYTES: usize = 1024 * 1024;
    const MAX_FETCH_OUTPUT: usize = 4097;
    #[cfg(not(test))]
    const LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);
    // Starting Git can take more than a second on shared CI runners.
    #[cfg(test)]
    const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
    static LOOKUP_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

    #[derive(PartialEq, Eq)]
    struct Checkout {
        path: PathBuf,
        git_path: PathBuf,
        common_path: PathBuf,
        directories: [(u64, u64); 3],
        config: Option<LocalFile>,
        worktree_config: Option<LocalFile>,
        head: LocalFile,
    }

    struct CheckoutAccess<'a> {
        access: AccessPolicy,
        ignored: &'a HashSet<String>,
    }

    /// Keep a local exclusion distinct from a temporary OS permission failure.
    #[derive(Debug)]
    struct ExcludedPath;

    impl std::fmt::Display for ExcludedPath {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Local policy excludes this Git path")
        }
    }

    impl std::error::Error for ExcludedPath {}

    fn capture_error(error: io::Error) -> CheckoutError {
        if error
            .get_ref()
            .is_some_and(|cause| cause.is::<ExcludedPath>())
        {
            CheckoutError::Absent
        } else {
            CheckoutError::Retry
        }
    }

    impl<'a> CheckoutAccess<'a> {
        fn new(ignored: &'a HashSet<String>) -> Self {
            Self {
                access: AccessPolicy::new(antiburn_local::paths::home_dir(), Default::default()),
                ignored,
            }
        }

        fn check_exclusion(&self, path: &Path) -> io::Result<()> {
            // Reject invalid drive syntax before the folder policy probes a
            // name that Windows could interpret as a device or stream.
            #[cfg(windows)]
            if !route_paths_equal(path, path) {
                return Err(invalid_checkout());
            }
            if is_ignored(path, self.ignored) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    ExcludedPath,
                ));
            }
            Ok(())
        }

        fn kind(&self, path: &Path) -> io::Result<Option<EntryKind>> {
            self.check_exclusion(path)?;
            self.access.kind(path).map_err(|access| match access {
                FolderAccess::Missing => io::ErrorKind::NotFound.into(),
                _ => invalid_checkout(),
            })
        }
    }

    pub(super) async fn capture_section(
        cwd: &Path,
        approved_root: &Path,
        ignored: Arc<HashSet<String>>,
    ) -> Result<MetadataSection, CheckoutError> {
        use CheckoutError::{Absent, Retry};
        let deadline = Instant::now() + LOOKUP_TIMEOUT;
        let _permit = timeout_at(deadline, LOOKUP_SLOTS.acquire())
            .await
            .map_err(|_| Retry)?
            .map_err(|_| Retry)?;
        let first = capture_snapshot(cwd, approved_root, Arc::clone(&ignored), deadline).await?;
        let (checkout, commit) = &first;
        let (config, _) = inspect_config(checkout, &ParsedOrigins::new(), deadline)
            .await
            .ok_or(Retry)?;
        if capture_snapshot(cwd, approved_root, ignored, deadline)
            .await
            .map_err(|_| Retry)?
            != first
        {
            return Err(Retry);
        }
        let commit = commit.as_ref().ok_or(Absent)?;
        let kind = if checkout.git_path == checkout.common_path {
            "checkout"
        } else {
            "worktree"
        };
        let mut data = json!({ "commit": commit, "kind": kind });
        if let Some(branch) = path_record(&checkout.head.bytes)
            .map_err(|_| Retry)?
            .strip_prefix("ref: refs/heads/")
            .filter(|branch| !branch.is_empty() && branch.len() <= 255)
        {
            data["branch"] = json!(branch);
        }
        if let Some((owner, name)) = config
            .origin
            .as_ref()
            .and_then(|origin| origin.as_label().strip_prefix("github.com/"))
            .and_then(|slug| slug.split_once('/'))
            .filter(|(owner, name)| {
                !owner.is_empty()
                    && owner.len() <= 39
                    && !owner.starts_with('-')
                    && !owner.ends_with('-')
                    && owner
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    && !name.is_empty()
                    && name.len() <= 100
                    && !matches!(*name, "." | "..")
                    && name.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                    })
            })
        {
            data["repository"] = json!({ "owner": owner, "name": name });
        }
        let unix_millis =
            u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
                .map_err(|_| Retry)?;
        let data_sha256 = Sha256::digest(serde_json::to_vec(&data).map_err(|_| Retry)?)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok(MetadataSection {
            schema: "antiburn.git-checkout.v1".into(),
            producer: MetadataProducer {
                name: "antiburn-desktop".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                unknown_fields: Default::default(),
            },
            observation: MetadataObservation::ObservedAt {
                unix_millis,
                unknown_fields: Default::default(),
            },
            evidence: vec![MetadataEvidence::LocalObservation {
                method: "git-checkout".into(),
                data_sha256,
                unknown_fields: Default::default(),
            }],
            data,
            unknown_fields: Default::default(),
        })
    }

    /// Resolve only detached HEAD or its exact branch in Git's files backend.
    /// Read through the same no-follow checks as checkout config. Do not open
    /// the object store or let Git resolve alternate refs or storage locations.
    async fn capture_snapshot(
        cwd: &Path,
        approved_root: &Path,
        ignored: Arc<HashSet<String>>,
        deadline: Instant,
    ) -> Result<(Checkout, Option<String>), CheckoutError> {
        use CheckoutError::{Absent, Retry};
        let cwd = cwd.to_owned();
        let approved_root = approved_root.to_owned();
        tokio::task::spawn_blocking(move || {
            let access = CheckoutAccess::new(&ignored);
            let checkout = checkout(&cwd, Some(&approved_root), &access, deadline)
                .map_err(capture_error)?
                .ok_or(Absent)?;
            let head = path_record(&checkout.head.bytes).map_err(|_| Retry)?;
            let commit = if let Some(reference) = head.strip_prefix("ref: ") {
                read_branch_head(&checkout.common_path, reference, &access, deadline)
                    .map_err(capture_error)?
            } else {
                Some(head.to_owned())
            };
            check_deadline(deadline).map_err(|_| Retry)?;
            let commit = commit.filter(|commit| {
                matches!(commit.len(), 40 | 64)
                    && commit
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            });
            Ok((checkout, commit))
        })
        .await
        .map_err(|_| Retry)?
    }

    fn read_branch_head(
        common: &Path,
        reference: &str,
        access: &CheckoutAccess<'_>,
        deadline: Instant,
    ) -> io::Result<Option<String>> {
        let Some(branch) = reference.strip_prefix("refs/heads/") else {
            return Ok(None);
        };
        if branch.len() > 255
            || branch
                .split('/')
                .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
            || branch.contains([' ', '\\', '~', '^', ':', '?', '*', '['])
            || branch.contains("..")
            || branch.contains("@{")
            || branch.ends_with('.')
        {
            return Ok(None);
        }
        match read_file(&common.join(reference), MAX_POINTER_BYTES, access, deadline) {
            Ok(file) => return Ok(path_record(&file.bytes).ok().map(str::to_owned)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let packed = match read_file(
            &common.join("packed-refs"),
            MAX_PACKED_REFS_BYTES,
            access,
            deadline,
        ) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut matching = packed
            .bytes
            .strip_suffix(b"\n")
            .ok_or_else(invalid_checkout)?
            .split(|byte| *byte == b'\n')
            .filter_map(|line| {
                let mut fields = line.splitn(2, |byte| *byte == b' ');
                let commit = fields.next()?;
                (fields.next()? == reference.as_bytes()).then_some(commit)
            });
        let Some(commit) = matching.next() else {
            return Ok(None);
        };
        Ok(std::str::from_utf8(commit)
            .ok()
            .filter(|_| matching.next().is_none())
            .map(str::to_owned))
    }

    #[derive(PartialEq, Eq)]
    struct LocalFile {
        generation: String,
        bytes: Vec<u8>,
    }

    /// Capture checks the file identity, change times and single hard link.
    fn file_generation(file: &File) -> io::Result<String> {
        antiburn_cloud_capture::file_generation_key_from_handles(&[file])
            .map_err(|_| invalid_checkout())
    }

    pub(super) async fn lookup(
        cwd: &Path,
        origins: Arc<ParsedOrigins>,
    ) -> Option<(CheckoutOrigin, Option<ParsedOrigin>)> {
        let deadline = Instant::now() + LOOKUP_TIMEOUT;
        let cwd = cwd.to_owned();
        // Let in-flight filesystem work finish with its permit held if the
        // caller times out. No further stage starts after the deadline.
        let task = tokio::spawn(async move {
            let _permit = timeout_at(deadline, LOOKUP_SLOTS.acquire())
                .await
                .ok()?
                .ok()?;
            inspect(&cwd, &origins, deadline).await
        });
        timeout_at(deadline, task).await.ok()?.ok()?
    }

    async fn inspect(
        cwd: &Path,
        origins: &ParsedOrigins,
        deadline: Instant,
    ) -> Option<(CheckoutOrigin, Option<ParsedOrigin>)> {
        let Some(first) = checkout_snapshot(cwd, deadline).await.ok()? else {
            return Some((CheckoutOrigin::Plain, None));
        };
        let (config, parsed) = inspect_config(&first, origins, deadline).await?;
        if checkout_snapshot(cwd, deadline).await.ok()?.as_ref() != Some(&first) {
            return None;
        }
        Some((
            CheckoutOrigin::Verified {
                checkout: first.path,
                origin: config.origin,
            },
            parsed,
        ))
    }

    async fn inspect_config(
        first: &Checkout,
        origins: &ParsedOrigins,
        deadline: Instant,
    ) -> Option<(OriginConfig, Option<ParsedOrigin>)> {
        if let Some(config) = &first.worktree_config
            && !worktree_config_preserves_origin(&config.bytes, deadline).await
        {
            return None;
        }
        let config_bytes = first.config.as_ref().map(|config| {
            (
                Sha256::digest(&config.bytes).into(),
                config.bytes.as_slice(),
            )
        });
        let direct_checkout = first.git_path == first.common_path;
        let mut config = if let Some((digest, bytes)) = config_bytes {
            if let Some(config) = origins.get(&digest) {
                config.clone()
            } else {
                OriginConfig {
                    origin: fetch_origin(bytes, deadline).await?,
                    direct_checkout_verified: false,
                }
            }
        } else {
            OriginConfig {
                origin: None,
                direct_checkout_verified: true,
            }
        };
        if direct_checkout
            && let Some((_, bytes)) = config_bytes
            && !config.direct_checkout_verified
        {
            if !core_allows_checkout(bytes, deadline).await {
                return None;
            }
            config.direct_checkout_verified = true;
        }
        let parsed = config_bytes.and_then(|(digest, _)| {
            (origins.get(&digest) != Some(&config)).then(|| (digest, config.clone()))
        });
        Some((config, parsed))
    }

    /// Read each complete snapshot in one blocking task. The lookup keeps its
    /// permit while a filesystem call finishes. Git process I/O stays async.
    async fn checkout_snapshot(cwd: &Path, deadline: Instant) -> io::Result<Option<Checkout>> {
        check_deadline(deadline)?;
        let cwd = cwd.to_owned();
        let snapshot = tokio::task::spawn_blocking(move || {
            checkout(&cwd, None, &CheckoutAccess::new(&HashSet::new()), deadline)
        })
        .await
        .map_err(io::Error::other)??;
        check_deadline(deadline)?;
        Ok(snapshot)
    }

    /// Stop at the first marker. For capture, probe only within the approved
    /// root, and open Git metadata only if that root owns the marker.
    fn checkout(
        cwd: &Path,
        approved_root: Option<&Path>,
        access: &CheckoutAccess<'_>,
        deadline: Instant,
    ) -> io::Result<Option<Checkout>> {
        if is_git_metadata_path(cwd) {
            return Err(invalid_checkout());
        }
        if approved_root.is_some_and(|root| !route_path_is_under(cwd, root)) {
            return Ok(None);
        }
        canonical_directory(cwd, access, deadline)?;
        for root in cwd.ancestors().take_while(|path| {
            approved_root.is_none_or(|approved| route_path_is_under(path, approved))
        }) {
            check_deadline(deadline)?;
            if let Some(marker) = access.kind(&root.join(".git"))? {
                if approved_root.is_some_and(|approved| !route_paths_equal(root, approved)) {
                    return Ok(None);
                }
                return verify_checkout(root, marker, access, deadline).map(Some);
            }
        }
        Ok(None)
    }

    fn verify_checkout(
        root: &Path,
        marker_kind: EntryKind,
        access: &CheckoutAccess<'_>,
        deadline: Instant,
    ) -> io::Result<Checkout> {
        let marker = root.join(".git");
        let (git_path, common_path) = if marker_kind == EntryKind::Directory {
            (marker.clone(), marker)
        } else if marker_kind == EntryKind::File {
            let pointer = read_file(&marker, MAX_POINTER_BYTES, access, deadline)?;
            let git_path = pointer_path(root, &pointer.bytes, b"gitdir: ")?;
            let registrations = git_path.parent().ok_or_else(invalid_checkout)?;
            if registrations.file_name() != Some(OsStr::new("worktrees")) {
                return Err(invalid_checkout());
            }
            let common_path = registrations.parent().ok_or_else(invalid_checkout)?;
            canonical_directory(&git_path, access, deadline)?;
            let common_pointer = read_file(
                &git_path.join("commondir"),
                MAX_POINTER_BYTES,
                access,
                deadline,
            )?;
            let backlink = read_file(
                &git_path.join("gitdir"),
                MAX_POINTER_BYTES,
                access,
                deadline,
            )?;
            if !route_paths_equal(
                &pointer_path(&git_path, &common_pointer.bytes, b"")?,
                common_path,
            ) || !route_paths_equal(&pointer_path(&git_path, &backlink.bytes, b"")?, &marker)
            {
                return Err(invalid_checkout());
            }
            (git_path.clone(), common_path.to_owned())
        } else {
            return Err(invalid_checkout());
        };
        let directories = [
            canonical_directory(root, access, deadline)?,
            canonical_directory(&git_path, access, deadline)?,
            canonical_directory(&common_path, access, deadline)?,
        ];
        let head = read_head(&git_path, access, deadline)?;
        check_deadline(deadline)?;
        if access.kind(&common_path.join("objects"))? != Some(EntryKind::Directory) {
            return Err(invalid_checkout());
        }
        check_deadline(deadline)?;
        if access.kind(&common_path.join("refs"))? != Some(EntryKind::Directory) {
            return Err(invalid_checkout());
        }
        let config = read_optional_config(
            &common_path.join("config"),
            MAX_CONFIG_BYTES,
            access,
            deadline,
        )?;
        let remaining = MAX_CONFIG_BYTES - config.as_ref().map_or(0, |config| config.bytes.len());
        let worktree_config = read_optional_config(
            &git_path.join("config.worktree"),
            remaining,
            access,
            deadline,
        )?;
        Ok(Checkout {
            path: root.to_owned(),
            git_path,
            common_path,
            directories,
            config,
            worktree_config,
            head,
        })
    }

    fn read_head(
        git: &Path,
        access: &CheckoutAccess<'_>,
        deadline: Instant,
    ) -> io::Result<LocalFile> {
        let file = read_file(&git.join("HEAD"), MAX_POINTER_BYTES, access, deadline)?;
        let head = path_record(&file.bytes)?;
        let is_symbolic = head
            .strip_prefix("ref: refs/")
            .is_some_and(|name| !name.is_empty());
        let is_detached =
            matches!(head.len(), 40 | 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !is_symbolic && !is_detached {
            return Err(invalid_checkout());
        }
        Ok(file)
    }

    /// Normalize Git's relative pointers without following symlinks. The caller
    /// must still verify the target directory or match the exact backlink.
    fn pointer_path(base: &Path, bytes: &[u8], prefix: &[u8]) -> io::Result<PathBuf> {
        let value = Path::new(path_record(
            bytes.strip_prefix(prefix).ok_or_else(invalid_checkout)?,
        )?);
        #[cfg(windows)]
        if value.is_absolute() {
            // The caller checks drive syntax before opening the target or
            // comparing it with the expected registration path.
            return Ok(value.to_owned());
        }
        let mut path = if value.is_absolute() {
            PathBuf::new()
        } else {
            base.to_owned()
        };
        let mut descended = value.is_absolute();
        for component in value.components() {
            match component {
                #[cfg(unix)]
                Component::RootDir => path.push("/"),
                Component::CurDir if !descended => {}
                Component::Normal(name) => {
                    #[cfg(windows)]
                    if name.as_encoded_bytes().contains(&b':') {
                        return Err(invalid_checkout());
                    }
                    descended = true;
                    path.push(name);
                }
                // An intermediate symlink can change the meaning of `name/..`.
                Component::ParentDir if !descended && path.pop() => {}
                _ => return Err(invalid_checkout()),
            }
        }
        Ok(path)
    }

    fn path_record(bytes: &[u8]) -> io::Result<&str> {
        let bytes = bytes
            .strip_suffix(b"\r\n")
            .or_else(|| bytes.strip_suffix(b"\n"))
            .ok_or_else(invalid_checkout)?;
        let text = std::str::from_utf8(bytes).map_err(|_| invalid_checkout())?;
        if text.is_empty() || text.len() > MAX_PATH_BYTES || text.chars().any(char::is_control) {
            return Err(invalid_checkout());
        }
        Ok(text)
    }

    fn canonical_directory(
        path: &Path,
        access: &CheckoutAccess<'_>,
        deadline: Instant,
    ) -> io::Result<(u64, u64)> {
        let text = path.to_str().ok_or_else(invalid_checkout)?;
        #[cfg(unix)]
        if path.components().collect::<PathBuf>().as_os_str() != path.as_os_str() {
            return Err(invalid_checkout());
        }
        if !path.is_absolute()
            || text.len() > MAX_PATH_BYTES
            || text.chars().any(char::is_control)
            || path.components().count() > MAX_DIRECTORY_DEPTH + 1
        {
            return Err(invalid_checkout());
        }
        check_deadline(deadline)?;
        access.check_exclusion(path)?;
        access
            .access
            .lexical_check(path)
            .map_err(|_| invalid_checkout())?;
        let identity = directory_identity(path)?;
        check_deadline(deadline)?;
        Ok(identity)
    }

    #[cfg(unix)]
    fn directory_identity(path: &Path) -> io::Result<(u64, u64)> {
        let directory = unix_paths::open_directory(path)?;
        if unix_paths::opened_path(&directory)?.as_os_str() != path.as_os_str() {
            return Err(invalid_checkout());
        }
        let metadata = directory.metadata()?;
        Ok((metadata.dev(), metadata.ino()))
    }

    #[cfg(unix)]
    fn open_file(path: &Path) -> io::Result<File> {
        let file = unix_paths::open_file(path)?;
        if unix_paths::opened_path(&file)?.as_os_str() != path.as_os_str() {
            return Err(invalid_checkout());
        }
        Ok(file)
    }

    /// Check the opened file before reading because the path can change after
    /// the first check.
    fn read_file(
        path: &Path,
        max_bytes: usize,
        access: &CheckoutAccess<'_>,
        deadline: Instant,
    ) -> io::Result<LocalFile> {
        check_deadline(deadline)?;
        match access.kind(path)? {
            Some(EntryKind::File) => {}
            None => return Err(io::ErrorKind::NotFound.into()),
            Some(_) => return Err(invalid_checkout()),
        }
        let mut file = open_file(path)?;
        check_deadline(deadline)?;
        let generation = file_generation(&file)?;
        let size = file.metadata()?.len();
        if size > max_bytes as u64 {
            return Err(invalid_checkout());
        }
        check_deadline(deadline)?;
        let mut bytes = Vec::new();
        (&mut file)
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut bytes)?;
        check_deadline(deadline)?;
        if bytes.len() as u64 != size || file_generation(&file)? != generation {
            return Err(invalid_checkout());
        }
        check_deadline(deadline)?;
        if file_generation(&open_file(path)?)? != generation {
            return Err(invalid_checkout());
        }
        Ok(LocalFile { generation, bytes })
    }

    fn check_deadline(deadline: Instant) -> io::Result<()> {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    pub(super) fn invalid_checkout() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Git checkout could not be verified",
        )
    }

    fn read_optional_config(
        path: &Path,
        max_bytes: usize,
        access: &CheckoutAccess<'_>,
        deadline: Instant,
    ) -> io::Result<Option<LocalFile>> {
        match read_file(path, max_bytes, access, deadline) {
            Ok(config) => Ok(Some(config)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Check any local file, even if the common config does not enable it.
    /// An include can hide an origin override and is not safe to follow here.
    async fn worktree_config_preserves_origin(bytes: &[u8], deadline: Instant) -> bool {
        read_config(
            bytes,
            &[
                "--name-only",
                "--get-regexp",
                "^(remote\\.origin\\.url|url\\..*\\.insteadof|include\\.path|includeif\\..*\\.path|core\\.worktree)$",
            ],
            1024,
            deadline,
        )
        .await
        .is_some_and(|output| output.is_empty())
    }

    async fn fetch_origin(bytes: &[u8], deadline: Instant) -> Option<Option<RepositoryOrigin>> {
        let output = read_config(
            bytes,
            &["--get-all", "remote.origin.url"],
            MAX_FETCH_OUTPUT,
            deadline,
        )
        .await?;
        Some(RepositoryOrigin::from_fetch_urls(&output))
    }

    /// A bare repository or an override does not prove the parent of `.git`.
    async fn core_allows_checkout(bytes: &[u8], deadline: Instant) -> bool {
        let output = read_config(
            bytes,
            &["--type=bool", "--get-regexp", "^core\\.(bare|worktree)$"],
            1024,
            deadline,
        )
        .await;
        matches!(output.as_deref(), Some(b"" | b"core.bare\nfalse\0"))
    }

    /// Let Git parse the already bounded bytes. Do not permit ambient config,
    /// includes, network protocols, or logs of config input and command output.
    async fn read_config(
        bytes: &[u8],
        query: &[&str],
        max_stdout_bytes: usize,
        deadline: Instant,
    ) -> Option<Vec<u8>> {
        let mut args = vec!["config", "--file", "-", "--no-includes", "--null"];
        args.extend_from_slice(query);
        #[cfg(windows)]
        let system_root = std::env::var("SystemRoot").ok()?;
        #[cfg(windows)]
        let current_dir = Path::new(&system_root);
        #[cfg(unix)]
        let current_dir = Path::new("/");
        let result = bounded_headless_output_with_stdin_and_policy(
            "git",
            &args,
            Some(bytes),
            BoundedOutputOptions {
                timeout: deadline.checked_duration_since(Instant::now())?,
                max_stdout_bytes,
                max_stderr_bytes: 1024,
                env: &[
                    ("LC_ALL", "C"),
                    ("GIT_CONFIG_NOSYSTEM", "1"),
                    #[cfg(windows)]
                    ("SystemRoot", &system_root),
                    (
                        "GIT_CONFIG_GLOBAL",
                        if cfg!(windows) { "NUL" } else { "/dev/null" },
                    ),
                    ("GIT_ALLOW_PROTOCOL", ""),
                    ("GIT_NO_LAZY_FETCH", "1"),
                    ("GIT_NO_REPLACE_OBJECTS", "1"),
                ],
                env_remove: &[],
                current_dir: Some(current_dir),
            },
            BoundedOutputPolicy {
                clear_env: true,
                fail_on_stdout_limit: true,
                kill_descendants_on_exit: true,
            },
        )
        .await
        .ok()?;
        if result.truncated {
            return None;
        }
        if result.status.success() {
            return Some(result.stdout);
        }
        (result.status.code() == Some(1) && result.stdout.is_empty()).then(Vec::new)
    }

    #[test]
    fn read_file_rejects_multiple_hard_links() {
        use std::fs;

        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let config = root.join("config");
        let bytes = b"[core]\n\tbare = false\n";
        fs::write(&config, bytes).unwrap();
        let ignored = HashSet::new();
        let access = CheckoutAccess::new(&ignored);
        let deadline = Instant::now() + LOOKUP_TIMEOUT;
        let file = read_file(&config, MAX_CONFIG_BYTES, &access, deadline).unwrap();
        assert_eq!(file.bytes.as_slice(), bytes);

        fs::hard_link(&config, root.join("config-link")).unwrap();
        assert!(matches!(
            read_file(&config, MAX_CONFIG_BYTES, &access, deadline),
            Err(error) if error.kind() == io::ErrorKind::InvalidData
        ));
    }

    #[test]
    fn capture_does_not_open_a_marker_at_an_unapproved_checkout() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let nested = root.join("nested");
        let child = nested.join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(nested.join(".git"), "invalid pointer\n").unwrap();
        let ignored = HashSet::new();
        let access = CheckoutAccess::new(&ignored);
        let deadline = Instant::now() + LOOKUP_TIMEOUT;
        assert!(
            checkout(&child, Some(&root), &access, deadline)
                .unwrap()
                .is_none()
        );
        assert!(
            checkout(&child, Some(&child), &access, deadline)
                .unwrap()
                .is_none()
        );
        assert!(checkout(&child, Some(&nested), &access, deadline).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use tokio::{fs as async_fs, process::Command};

    const ORIGIN: &str = "https://git.example.test/Org/Repo.git";
    const ORIGIN_LABEL: &str = "endpoint-v2:git.example.test/Org/Repo.git";

    async fn git(cwd: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .await
            .expect("run Git on the synthetic repository");
        assert!(output.status.success(), "synthetic Git command failed");
    }

    async fn repo(path: &Path) {
        async_fs::create_dir(path)
            .await
            .expect("create synthetic checkout");
        git(path, &["init", "--quiet"]).await;
        git(path, &["config", "--local", "remote.origin.url", ORIGIN]).await;
    }

    fn assert_origin(result: CheckoutOrigin, expected_checkout: &Path, expected_origin: &str) {
        let CheckoutOrigin::Verified {
            checkout,
            origin: Some(origin),
        } = result
        else {
            panic!("expected a verified checkout and origin");
        };
        assert_eq!(checkout, expected_checkout);
        assert_eq!(origin.as_label(), expected_origin);
    }

    #[tokio::test]
    async fn plain_and_originless_checkout_are_distinct() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        assert_eq!(lookup_checkout_origin(&root).await, CheckoutOrigin::Plain);
        let project = root.join("project");
        repo(&project).await;
        git(&project, &["config", "--local", "core.bare", "no"]).await;
        assert_origin(
            lookup_checkout_origin(&project).await,
            &project,
            ORIGIN_LABEL,
        );
        git(
            &project,
            &["config", "--local", "--unset", "remote.origin.url"],
        )
        .await;
        assert_eq!(
            lookup_checkout_origin(&project).await,
            CheckoutOrigin::Verified {
                checkout: project,
                origin: None
            }
        );
    }

    #[tokio::test]
    async fn checkout_replacement_requires_a_new_head_observation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let checkout = root.join("project");
        let nested = checkout.join("src");
        let head = checkout.join(".git/HEAD");
        repo(&checkout).await;
        async_fs::create_dir(&nested).await.unwrap();
        let first = "a".repeat(40);
        async_fs::write(&head, format!("{first}\n")).await.unwrap();
        let original = capture_section(&nested, &checkout, HashSet::new())
            .await
            .unwrap();
        assert_eq!(original.data["commit"], first);
        assert!(
            capture_section(&nested, &nested, HashSet::new())
                .await
                .is_err()
        );

        async_fs::rename(&checkout, root.join("old")).await.unwrap();
        assert!(
            capture_section(&nested, &checkout, HashSet::new())
                .await
                .is_err()
        );
        repo(&checkout).await;
        async_fs::create_dir(&nested).await.unwrap();
        assert!(
            capture_section(&nested, &checkout, HashSet::new())
                .await
                .is_err()
        );
        let second = "b".repeat(40);
        async_fs::write(&head, format!("{second}\n")).await.unwrap();
        let replacement = capture_section(&nested, &checkout, HashSet::new())
            .await
            .unwrap();
        assert_eq!(replacement.data["commit"], second);
        assert_eq!(original.data["commit"], first);
        assert_ne!(original.evidence, replacement.evidence);
    }

    #[tokio::test]
    async fn capture_observes_the_approved_checkout_at_its_current_head() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let project = root.join("project");
        repo(&project).await;
        git(
            &project,
            &[
                "-c",
                "user.name=Synthetic",
                "-c",
                "user.email=synthetic@example.test",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "initial",
            ],
        )
        .await;
        git(&project, &["branch", "-M", "synthetic-branch"]).await;
        git(
            &project,
            &[
                "config",
                "remote.origin.url",
                "git@github.com:example-owner/example-repo.git",
            ],
        )
        .await;
        let nested = project.join("src");
        fs::create_dir(&nested).unwrap();
        assert!(
            capture_section(&nested, &nested, HashSet::new())
                .await
                .is_err()
        );
        let section = capture_section(&nested, &project, HashSet::new())
            .await
            .unwrap();
        assert_eq!(section.schema, "antiburn.git-checkout.v1");
        assert_eq!(section.data["kind"], "checkout");
        assert_eq!(section.data["branch"], "synthetic-branch");
        assert_eq!(section.data["repository"]["owner"], "example-owner");
        assert_eq!(section.data["repository"]["name"], "example-repo");
        let config = project.join(".git/config");
        let contents = fs::read_to_string(&config).unwrap();
        fs::write(
            config,
            contents.replace("git@github.com:", "https://synthetic@github.com/"),
        )
        .unwrap();
        assert_origin(
            lookup_checkout_origin(&project).await,
            &project,
            "github.com/example-owner/example-repo",
        );
        git(&project, &["pack-refs", "--all"]).await;
        assert!(!project.join(".git/refs/heads/synthetic-branch").exists());
        let packed = capture_section(&nested, &project, HashSet::new())
            .await
            .unwrap();
        assert_eq!(packed.data, section.data);
        let linked = root.join("linked");
        git(
            &project,
            &["worktree", "add", "--quiet", "--detach", "../linked"],
        )
        .await;
        let worktree = capture_section(&linked, &linked, HashSet::new())
            .await
            .unwrap();
        assert_eq!(worktree.data["kind"], "worktree");
        assert!(worktree.data.get("branch").is_none());
        assert_eq!(worktree.data["commit"], section.data["commit"]);

        // HEAD still records the same ID when the object files are unavailable.
        let objects = project.join(".git/objects");
        fs::rename(&objects, root.join("synthetic-objects")).unwrap();
        fs::create_dir(&objects).unwrap();
        let without_objects = capture_section(&nested, &project, HashSet::new())
            .await
            .unwrap();
        assert_eq!(without_objects.data, section.data);
    }

    #[tokio::test]
    async fn capture_applies_exclusions_to_every_linked_metadata_path() {
        const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let project = root.join("project");
        let linked = root.join("linked");
        repo(&project).await;
        let common = project.join(".git");
        register_linked_checkout(&common, &linked).await.unwrap();
        let registration = common.join("worktrees/linked");
        let loose = common.join("refs/heads/synthetic");
        let packed = common.join("packed-refs");
        fs::write(&loose, format!("{COMMIT}\n")).unwrap();
        fs::write(&packed, format!("{COMMIT} refs/heads/synthetic\n")).unwrap();

        let metadata = capture_section(&linked, &linked, HashSet::new())
            .await
            .unwrap();
        assert_eq!(metadata.data["kind"], "worktree");
        assert_eq!(metadata.data["branch"], "synthetic");
        assert_eq!(metadata.data["commit"], COMMIT);
        for excluded in [
            linked.clone(),
            linked.join(".git"),
            project,
            common.clone(),
            common.join("worktrees"),
            registration.clone(),
            registration.join("gitdir"),
            registration.join("commondir"),
            registration.join("HEAD"),
            registration.join("config.worktree"),
            common.join("objects"),
            common.join("config"),
            common.join("refs"),
            loose.clone(),
        ] {
            let ignored = [excluded.to_str().unwrap().into()].into();
            assert_eq!(
                capture_section(&linked, &linked, ignored)
                    .await
                    .unwrap_err(),
                CheckoutError::Absent,
                "{excluded:?}"
            );
        }

        fs::remove_file(&loose).unwrap();
        let metadata = capture_section(&linked, &linked, HashSet::new())
            .await
            .unwrap();
        assert_eq!(metadata.data["commit"], COMMIT);
        let ignored = [packed.to_str().unwrap().into()].into();
        assert_eq!(
            capture_section(&linked, &linked, ignored)
                .await
                .unwrap_err(),
            CheckoutError::Absent
        );
    }

    #[tokio::test]
    async fn capture_keeps_an_approved_submodule_with_its_own_git_directory() {
        const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let project = root.join("project");
        let submodule = project.join("example");
        repo(&project).await;
        repo(&submodule).await;
        git(
            &project,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{COMMIT},example"),
            ],
        )
        .await;
        fs::write(submodule.join(".git/HEAD"), format!("{COMMIT}\n")).unwrap();

        assert!(
            capture_section(&submodule, &project, HashSet::new())
                .await
                .is_err()
        );
        let section = capture_section(&submodule, &submodule, HashSet::new())
            .await
            .unwrap();
        assert_eq!(section.data["kind"], "checkout");
        assert_eq!(section.data["commit"], COMMIT);
    }

    async fn register_linked_checkout(common: &Path, linked: &Path) -> std::io::Result<()> {
        async_fs::create_dir(linked).await?;
        let marker = linked.join(".git");
        let registration = common.join("worktrees/linked");
        async_fs::create_dir_all(&registration).await?;
        async_fs::write(&marker, format!("gitdir: {}\n", registration.display())).await?;
        async_fs::write(
            registration.join("gitdir"),
            format!("{}\n", marker.display()),
        )
        .await?;
        async_fs::write(registration.join("commondir"), "../..\n").await?;
        async_fs::write(registration.join("HEAD"), "ref: refs/heads/synthetic\n").await
    }

    #[tokio::test]
    async fn linked_checkout_uses_the_origin_of_a_bare_repository_named_dot_git() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let bare = root.join(".git");
        async_fs::create_dir(&bare).await.unwrap();
        git(&bare, &["init", "--bare", "--quiet"]).await;
        git(&bare, &["config", "--local", "remote.origin.url", ORIGIN]).await;
        let linked = root.join("linked");
        register_linked_checkout(&bare, &linked)
            .await
            .expect("register linked checkout");

        assert_origin(lookup_checkout_origin(&linked).await, &linked, ORIGIN_LABEL);
        assert_eq!(
            lookup_checkout_origin(&root).await,
            CheckoutOrigin::UnverifiedGit
        );
    }

    #[tokio::test]
    async fn expanded_conditional_includes_do_not_invalidate_the_fetch_origin() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let project = root.join("project");
        let linked = root.join("linked");
        repo(&project).await;
        let common = project.join(".git");
        register_linked_checkout(&common, &linked)
            .await
            .expect("register linked checkout");

        let path = common.join("config");
        let mut config = async_fs::read_to_string(&path).await.unwrap();
        config.push_str(&format!("\n[includeIf \"gitdir:/{}\"]\n", "x".repeat(5000)));
        config.push_str(&"\tpath = /synthetic-include\n".repeat(80));
        async_fs::write(path, config).await.unwrap();

        let mut cache = CheckoutOriginCache::default();
        assert_origin(cache.lookup(&linked).await, &linked, ORIGIN_LABEL);
        assert_origin(cache.lookup(&project).await, &project, ORIGIN_LABEL);
        assert_eq!(cache.origin_parses, 1);
    }

    #[tokio::test]
    async fn linked_checkout_rejects_a_worktree_fetch_override_on_a_cache_hit() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let project = root.join("project");
        let linked = root.join("linked");
        repo(&project).await;
        git(
            &project,
            &[
                "-c",
                "user.name=Synthetic",
                "-c",
                "user.email=synthetic@example.test",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "initial",
            ],
        )
        .await;
        git(
            &project,
            &["worktree", "add", "--quiet", "--detach", "../linked"],
        )
        .await;
        git(
            &project,
            &[
                "config",
                "--local",
                "remote.origin.pushurl",
                "https://push.example.test/Org/Repo",
            ],
        )
        .await;
        git(
            &project,
            &["config", "--local", "extensions.worktreeConfig", "true"],
        )
        .await;
        git(&linked, &["config", "--worktree", "user.name", "Synthetic"]).await;
        let nested = linked.join("src");
        fs::create_dir(&nested).unwrap();
        let mut cache = CheckoutOriginCache::default();
        assert_origin(cache.lookup(&nested).await, &linked, ORIGIN_LABEL);
        assert_eq!(cache.origin_parses, 1);
        git(
            &linked,
            &[
                "config",
                "--worktree",
                "remote.origin.url",
                "https://override.example.test/Org/Repo",
            ],
        )
        .await;
        assert_eq!(cache.lookup(&nested).await, CheckoutOrigin::UnverifiedGit);
        git(
            &linked,
            &["config", "--worktree", "--unset", "remote.origin.url"],
        )
        .await;
        git(
            &linked,
            &["config", "--worktree", "include.path", "unverified-config"],
        )
        .await;
        assert_eq!(cache.lookup(&nested).await, CheckoutOrigin::UnverifiedGit);
        assert_eq!(cache.origin_parses, 1);
        let copied = root.join("copied");
        fs::create_dir(&copied).unwrap();
        fs::copy(linked.join(".git"), copied.join(".git")).unwrap();
        assert_eq!(
            lookup_checkout_origin(&copied).await,
            CheckoutOrigin::UnverifiedGit
        );
    }

    #[tokio::test]
    async fn broken_nested_marker_does_not_inherit_the_parent_origin() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let project = root.join("project");
        repo(&project).await;
        let child = project.join("child");
        fs::create_dir(&child).unwrap();
        fs::write(child.join(".git"), "broken\n").unwrap();
        assert_eq!(
            lookup_checkout_origin(&child).await,
            CheckoutOrigin::UnverifiedGit
        );
        assert_origin(
            lookup_checkout_origin(&project).await,
            &project,
            ORIGIN_LABEL,
        );
    }

    #[tokio::test]
    async fn a_live_origin_edit_replaces_old_evidence() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let project = root.join("project");
        repo(&project).await;
        let mut cache = CheckoutOriginCache::default();
        assert_origin(cache.lookup(&project).await, &project, ORIGIN_LABEL);
        assert_eq!(cache.origin_parses, 1);
        let config = project.join(".git/config");
        let modified = config.metadata().unwrap().modified().unwrap();
        let bytes = fs::read_to_string(&config).unwrap();
        let updated = bytes.replace(ORIGIN, "https://git.example.test/Org/Next.git");
        assert_eq!(updated.len(), bytes.len());
        fs::write(&config, updated).unwrap();
        fs::File::options()
            .write(true)
            .open(&config)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert_origin(
            cache.lookup(&project).await,
            &project,
            "endpoint-v2:git.example.test/Org/Next.git",
        );
        assert_eq!(cache.origin_parses, 2);
        assert_origin(
            lookup_checkout_origin(&project).await,
            &project,
            "endpoint-v2:git.example.test/Org/Next.git",
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn lookup_reuses_origin_with_4096_registered_worktrees() {
        let temporary = tempfile::tempdir().unwrap();
        let root = async_fs::canonicalize(temporary.path()).await.unwrap();
        let project = root.join("project");
        let template = root.join("template");
        repo(&project).await;
        git(
            &project,
            &[
                "-c",
                "user.name=Synthetic",
                "-c",
                "user.email=synthetic@example.test",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "initial",
            ],
        )
        .await;
        git(
            &project,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                template.to_str().unwrap(),
            ],
        )
        .await;
        let registry = project.join(".git/worktrees");
        let head = async_fs::read(registry.join("template/HEAD"))
            .await
            .unwrap();
        let worktrees = root.join("synthetic");
        async_fs::create_dir(&worktrees).await.unwrap();
        for index in 1..4096 {
            let name = format!("worktree-{index:04}");
            let checkout = worktrees.join(&name);
            let registration = registry.join(&name);
            let (checkout_dir, registration_dir) = tokio::join!(
                async_fs::create_dir(&checkout),
                async_fs::create_dir(&registration)
            );
            checkout_dir.unwrap();
            registration_dir.unwrap();
            let marker = checkout.join(".git");
            let (pointer, backlink, common, detached_head) = tokio::join!(
                async_fs::write(&marker, format!("gitdir: {}\n", registration.display())),
                async_fs::write(
                    registration.join("gitdir"),
                    format!("{}\n", marker.display())
                ),
                async_fs::write(registration.join("commondir"), b"../..\n"),
                async_fs::write(registration.join("HEAD"), &head)
            );
            pointer.unwrap();
            backlink.unwrap();
            common.unwrap();
            detached_head.unwrap();
        }
        let mut entries = async_fs::read_dir(&registry).await.unwrap();
        let mut count = 0;
        while entries.next_entry().await.unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 4096);
        drop(entries);

        // Search permission permits exact pointer lookup but not enumeration.
        let permissions = async_fs::metadata(&registry).await.unwrap().permissions();
        async_fs::set_permissions(&registry, fs::Permissions::from_mode(0o111))
            .await
            .unwrap();
        let listing = async_fs::read_dir(&registry).await;
        let mut cache = CheckoutOriginCache::default();
        let first = cache.lookup(&template).await;
        let last_path = worktrees.join("worktree-4095");
        let last = cache.lookup(&last_path).await;
        async_fs::set_permissions(&registry, permissions)
            .await
            .unwrap();

        match listing {
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied),
            Ok(_) => {
                // SAFETY: `geteuid` reads the current process identity only.
                assert_eq!(
                    unsafe { libc::geteuid() },
                    0,
                    "registry must not be listable"
                );
            }
        }
        assert_origin(first, &template, ORIGIN_LABEL);
        assert_origin(last, &last_path, ORIGIN_LABEL);
        assert_eq!(cache.origin_parses, 1);

        async_fs::write(registry.join("worktree-4095/gitdir"), b"/wrong/.git\n")
            .await
            .unwrap();
        assert_eq!(
            cache.lookup(&last_path).await,
            CheckoutOrigin::UnverifiedGit
        );
        assert_eq!(cache.origin_parses, 1);
    }

    #[tokio::test]
    async fn aliases_metadata_directories_and_oversized_config_are_unverified() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let project = root.join("project");
        repo(&project).await;
        let alias = root.join("alias");
        #[cfg(unix)]
        symlink(&project, &alias).unwrap();
        #[cfg(windows)]
        assert!(
            Command::new("cmd.exe")
                .current_dir(temporary.path())
                .args(["/D", "/C", "mklink", "/J", "alias", "project"])
                .output()
                .await
                .unwrap()
                .status
                .success()
        );
        assert_eq!(
            lookup_checkout_origin(&alias).await,
            CheckoutOrigin::UnverifiedGit
        );
        assert_eq!(
            lookup_checkout_origin(&project.join(".git/objects")).await,
            CheckoutOrigin::UnverifiedGit
        );
        let config = project.join(".git/config");
        fs::OpenOptions::new()
            .write(true)
            .open(config)
            .unwrap()
            .set_len(64 * 1024 + 1)
            .unwrap();
        assert_eq!(
            lookup_checkout_origin(&project).await,
            CheckoutOrigin::UnverifiedGit
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn drive_spelling_preserves_approval_and_exclusions_for_linked_checkouts() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let project = root.join("project");
        repo(&project).await;
        let linked = root.join("linked");
        let common = project.join(".git");
        register_linked_checkout(&common, &linked).await.unwrap();
        let ordinary = |path: &Path| {
            path.to_str()
                .unwrap()
                .strip_prefix(r"\\?\")
                .unwrap()
                .replace('\\', "/")
        };
        let registration = common.join("worktrees/linked");
        fs::write(
            linked.join(".git"),
            format!("gitdir: {}\n", ordinary(&registration)),
        )
        .unwrap();
        fs::write(
            registration.join("HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        let cwd = PathBuf::from(ordinary(&linked));
        assert_origin(lookup_checkout_origin(&cwd).await, &cwd, ORIGIN_LABEL);
        let section = capture_section(&cwd, &linked, HashSet::new())
            .await
            .unwrap();
        assert_eq!(section.data["kind"], "worktree");
        let ignored = [common.join("CONFIG").to_str().unwrap().to_owned()].into();
        assert_eq!(
            capture_section(&cwd, &linked, ignored).await.unwrap_err(),
            CheckoutError::Absent
        );
    }
}
