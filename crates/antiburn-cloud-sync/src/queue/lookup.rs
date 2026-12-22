//! Keep authorized lookup results separate from local uploads and their receipts.

use super::{
    CHECKOUT_SCAN_VERSION, Delivery, MAX_BATCH_DELIVERIES, Queue, SourceObservation, now_ms,
    observations, valid_fingerprint,
};
use crate::policy::{PolicyError, PolicySnapshot, PolicyStore, Routing, Workspace, resolve};
use antiburn_cloud_capture::{Relationship, RelationshipProof, SourceLocator};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fmt::Write};

type Result<T> = std::result::Result<T, PolicyError>;

/// An accepted capture from an authorized response for the exact requested pair.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LookupAcceptance {
    pub workspace: Workspace,
    pub source_id: String,
    pub activity_sha256: String,
    pub capture_id: String,
    pub source_fingerprint: String,
}

/// Keep the tuple order stable across devices. Local paths, read times and
/// title sequence numbers differ even for the same provider activity.
pub(super) fn digest(
    locator: &SourceLocator,
    activity: &str,
    time: i64,
    title: Option<&str>,
) -> Option<String> {
    if activity.is_empty()
        || activity.len() > 512
        || activity.chars().any(char::is_control)
        || time <= 0
        || locator.native_session_id.is_empty()
        || title.is_some_and(|value| {
            !valid_fingerprint(value) || !antiburn_cloud_capture::title::supports(locator.format)
        })
    {
        return None;
    }
    let bytes = serde_json::to_vec(&(
        "lookup-v1",
        activity,
        time,
        title,
        locator.format,
        &locator.native_session_id,
        &locator.native_agent_id,
        CHECKOUT_SCAN_VERSION,
    ))
    .ok()?;
    Some(sha256_hex(&bytes))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}").expect("writing a byte to a String cannot fail");
    }
    hex
}

impl SourceObservation {
    /// Bind the full provider proof before checking receipts. Two Claude
    /// launches can share a parent while identifying different calls.
    /// An unresolved launch can still have a valid call ID.
    pub fn bind_relationship(&mut self, selected: &RelationshipProof) -> Result<()> {
        match selected.relationship() {
            Relationship::Unknown => {}
            Relationship::Child {
                parent_source_id,
                proof,
            }
            | Relationship::Fork {
                parent_source_id,
                proof,
            } => {
                if parent_source_id == &self.source_id
                    || proof.is_empty()
                    || parent_source_id
                        .strip_prefix(&self.locator.source_scope_id)
                        .and_then(|key| key.strip_prefix('/'))
                        .is_none_or(str::is_empty)
                {
                    return Err(PolicyError::InvalidRecord);
                }
            }
        }
        self.fence.relationship_digest = selected.digest().map(str::to_owned);
        self.verified_no_work = false;
        Ok(())
    }

    /// Check the pinned Pi file and the exact route selected for a lookup
    /// before comparing an older capture without folder admission.
    pub fn matches_lookup_route(
        &self,
        delivery: &Delivery,
        read: &antiburn_cloud_capture::routing::RoutingEvidence,
    ) -> bool {
        let mut routes = self
            .evidence
            .routes
            .iter()
            .filter(|route| match route {
                crate::policy::RouteEvidence::PiOrigin(..) => delivery.pi_origin_cwd.is_some(),
                crate::policy::RouteEvidence::PiRepositoryAction(..) => {
                    delivery.pi_origin_cwd.is_none()
                }
                _ => false,
            })
            .peekable();
        self.locator.format == antiburn_cloud_capture::CaptureSourceKind::PiJsonl
            && self.source_id == delivery.identity.source_id
            && self.source_version == read.file_generation
            && delivery.source_version == read.file_generation
            && delivery
                .pi_origin_cwd
                .as_ref()
                .is_none_or(|cwd| cwd == &read.recorded_cwd)
            && routes.peek().is_some()
            && routes.all(|route| route.matches_pi(read))
    }

    /// Compute the lookup key before measuring the export.
    pub fn lookup_digest(&self) -> Option<String> {
        let activity = self.evidence.activity.as_ref()?;
        digest(
            &self.locator,
            &observations::selection_activity(
                &activity.id,
                self.fence.relationship_digest.as_deref(),
            ),
            activity.unix_millis,
            self.title_fingerprint.as_deref(),
        )
    }
}

impl Delivery {
    /// Compare a new read with the edge selected before lookup or export.
    pub fn matches_relationship(&self, proof: &RelationshipProof) -> bool {
        let selected = self
            .activity_and_title()
            .0
            .rsplit_once(":relationship-v1:")
            .map(|(_, digest)| digest)
            .filter(|digest| valid_fingerprint(digest));
        proof.digest() == selected
    }

    /// Bind a reservation to the same provider activity as discovery.
    pub fn lookup_digest(&self) -> Option<String> {
        let (activity, title) = self.activity_and_title();
        digest(&self.locator, activity, self.activity_at_ms, title)
    }
}

#[derive(Default)]
struct LookupStatus {
    needed: Vec<Workspace>,
    delivery: Option<Delivery>,
    expired_retry: Option<i64>,
    any_restored: bool,
    all_restored: bool,
}

enum LookupCheck {
    Receipts,
    Destinations,
    Delivery(Workspace),
}

impl Queue {
    /// Return the destinations that still need an authorized server lookup.
    pub async fn lookup_needed(
        &self,
        policy: &PolicySnapshot,
        observation: &SourceObservation,
    ) -> Result<Vec<Workspace>> {
        Ok(self
            .lookup_needed_page(policy, &[observation])
            .await?
            .remove(0))
    }

    /// Check up to `MAX_BATCH_DELIVERIES` observations from one provider scope
    /// in a single snapshot. Results follow input order.
    /// Recheck each destination before sending a request.
    pub async fn lookup_needed_page(
        &self,
        policy: &PolicySnapshot,
        observations: &[&SourceObservation],
    ) -> Result<Vec<Vec<Workspace>>> {
        Ok(self
            .lookup_page(policy, observations, LookupCheck::Destinations)
            .await?
            .into_iter()
            .map(|status| status.needed)
            .collect())
    }

    /// Return true if at least one current destination has an exact lookup receipt.
    pub async fn has_lookup(
        &self,
        policy: &PolicySnapshot,
        observation: &SourceObservation,
    ) -> Result<bool> {
        Ok(self
            .lookup_page(policy, &[observation], LookupCheck::Receipts)
            .await?
            .remove(0)
            .any_restored)
    }

    /// Build an in-memory route for source checks before lookup. An empty
    /// capture ID prevents enqueue. Retire the expired deadline but keep the
    /// row until routing commits. A preview alone cannot refresh saved work.
    pub async fn lookup_delivery(
        &self,
        policy: &PolicySnapshot,
        observation: &SourceObservation,
        workspace: &Workspace,
    ) -> Result<Option<Delivery>> {
        Ok(self
            .lookup_delivery_page(policy, &[observation], workspace)
            .await?
            .remove(0))
    }

    /// Select one destination in input order for the same page limits as
    /// [`Self::lookup_needed_page`]. Call again after
    /// measuring fingerprints so a changed approval or retry can stop dispatch.
    pub async fn lookup_delivery_page(
        &self,
        policy: &PolicySnapshot,
        observations: &[&SourceObservation],
        workspace: &Workspace,
    ) -> Result<Vec<Option<Delivery>>> {
        let mut statuses = self
            .lookup_page(
                policy,
                observations,
                LookupCheck::Delivery(workspace.clone()),
            )
            .await?;
        if statuses.iter().any(|status| status.expired_retry.is_some()) {
            let key = serde_json::to_string(workspace)?;
            let owner = workspace.owner.clone();
            let revision = policy.revision;
            statuses = self
                .write(move |tx| {
                    if Queue::paused_in(tx, &owner)?
                        || PolicyStore::revision(tx, &owner)? != revision
                    {
                        statuses.fill_with(LookupStatus::default);
                        return Ok::<_, PolicyError>(statuses);
                    }
                    let mut retire = tx.prepare(
                        "UPDATE sync_lookup_retries SET retry_at_ms = 0
                         WHERE workspace = ?1 AND source_id = ?2 AND revision = ?3 AND retry_at_ms = ?4",
                    )?;
                    for status in &mut statuses {
                        let (Some(deadline), Some(delivery)) =
                            (status.expired_retry, &status.delivery)
                        else {
                            continue;
                        };
                        if retire.execute(params![
                            key,
                            delivery.identity.source_id,
                            revision,
                            deadline
                        ])? == 0
                        {
                            status.delivery = None;
                        }
                    }
                    Ok(statuses)
                })
                .await?;
        }
        Ok(statuses.into_iter().map(|status| status.delivery).collect())
    }

    /// Skip measurement only when every current route has an exact lookup receipt.
    pub async fn verify_lookup(
        &self,
        policy: &PolicySnapshot,
        observation: &mut SourceObservation,
    ) -> Result<bool> {
        self.apply_lookup(policy, observation).await?;
        Ok(observation.verified_no_work)
    }

    /// Return whether any route has a receipt. Skip measurement only if all
    /// routes have one in the same read transaction.
    pub async fn apply_lookup(
        &self,
        policy: &PolicySnapshot,
        observation: &mut SourceObservation,
    ) -> Result<bool> {
        observation.verified_no_work = false;
        Ok(self.apply_lookup_page(policy, &mut [observation]).await?[0])
    }

    /// Check final receipts for one provider page after all requests finish.
    /// Return one binding flag per input. Leave earlier verified reads alone.
    /// Routing checks the revision and receipts again when the page commits.
    pub async fn apply_lookup_page(
        &self,
        policy: &PolicySnapshot,
        observations: &mut [&mut SourceObservation],
    ) -> Result<Vec<bool>> {
        if observations.len() > MAX_BATCH_DELIVERIES {
            return Err(PolicyError::InvalidRecord);
        }
        let reads = observations
            .iter()
            .filter(|read| !read.verified_no_work)
            .map(|read| &**read)
            .collect::<Vec<_>>();
        let statuses = self
            .lookup_page(policy, &reads, LookupCheck::Receipts)
            .await?;
        let mut bound = vec![false; observations.len()];
        for ((index, read), status) in observations
            .iter_mut()
            .enumerate()
            .filter(|(_, read)| !read.verified_no_work)
            .zip(statuses)
        {
            bound[index] = status.any_restored;
            if status.all_restored {
                read.source_version.clear();
                read.verified_no_work = true;
            }
        }
        Ok(bound)
    }

    async fn lookup_page(
        &self,
        policy: &PolicySnapshot,
        observations: &[&SourceObservation],
        check: LookupCheck,
    ) -> Result<Vec<LookupStatus>> {
        let Some(first) = observations.first() else {
            return Ok(Vec::new());
        };
        let count = observations.len();
        let scope = first.evidence.source_scope.clone();
        if count > MAX_BATCH_DELIVERIES
            || observations
                .iter()
                .any(|read| read.evidence.source_scope != scope)
        {
            return Err(PolicyError::InvalidRecord);
        }
        let empty = move || (0..count).map(|_| LookupStatus::default()).collect();
        let Some(first) = policy.approvals_for_scope(&scope).next() else {
            return Ok(empty());
        };
        let owner = first.workspace.owner.clone();
        let revision = policy.revision;
        let mut reads = Vec::with_capacity(count);
        for &observation in observations {
            let Some(digest) = observation.lookup_digest() else {
                reads.push(None);
                continue;
            };
            let (_, read) = observations::validate_observation(
                &owner,
                &scope,
                revision,
                1,
                observation.clone(),
            )?;
            reads.push(Some((observation.source_id.clone(), digest, read)));
        }
        if reads.iter().all(Option::is_none) {
            return Ok(empty());
        }
        self.read(move |tx| {
            if Queue::paused_in(tx, &owner)? || PolicyStore::revision(tx, &owner)? != revision {
                return Ok(empty());
            }
            let policy = PolicyStore::load_for_scope(tx, &owner, &scope)?;
            let owner = serde_json::to_string(&owner)?;
            reads
                .into_iter()
                .map(|entry| {
                    let Some((source, digest, read)) = entry else {
                        return Ok(LookupStatus::default());
                    };
                    lookup_status(tx, &owner, &policy, &check, &source, &digest, &read)
                })
                .collect()
        })
        .await
    }
}

fn lookup_status(
    tx: &Transaction<'_>,
    owner: &str,
    policy: &PolicySnapshot,
    check: &LookupCheck,
    source: &str,
    digest: &str,
    read: &observations::SavedObservation,
) -> Result<LookupStatus> {
    let time = read
        .evidence
        .activity
        .as_ref()
        .ok_or(PolicyError::InvalidActivity)?
        .unix_millis;
    let Routing::Matched(routes) = resolve(policy, &read.evidence) else {
        return Ok(LookupStatus::default());
    };
    if routes.is_empty() {
        return Ok(LookupStatus::default());
    }
    let plans = observations::DeliveryRoutes::new(tx, owner, policy, read)?;
    let mut status = LookupStatus {
        all_restored: true,
        ..Default::default()
    };
    for (workspace, approvals) in routes {
        if matches!(check, LookupCheck::Delivery(wanted) if wanted != &workspace) {
            continue;
        }
        let Some((ids, route)) = plans.select(&workspace, &approvals) else {
            status.all_restored = false;
            continue;
        };
        if restored(tx, &workspace, source, digest, policy.revision)? {
            status.any_restored = true;
            continue;
        }
        status.all_restored = false;
        // Local deliveries and retry deadlines only affect dispatch.
        // Routing checks them again when it commits the page.
        if matches!(check, LookupCheck::Receipts) {
            continue;
        }
        let retry = retry_at(tx, &workspace, source, policy.revision)?;
        if pending(tx, &workspace, source)?
            || retry.is_some_and(|at| at > now_ms())
            || accepted(tx, &workspace, source, time, digest)?
        {
            continue;
        }
        if matches!(check, LookupCheck::Delivery(_)) {
            status.expired_retry = retry;
            status.delivery = Some(observations::routed_delivery(
                read,
                workspace,
                ids,
                route,
                String::new(),
                read.activity_key()?,
            )?);
        } else {
            status.needed.push(workspace);
        }
    }
    Ok(status)
}

impl Queue {
    /// Delay only these source lookups under the current grant. Use zero
    /// after a successful lookup with no accepted copy.
    pub async fn defer_lookup(
        &self,
        workspace: &Workspace,
        source_ids: Vec<String>,
        revision: i64,
        delay: std::time::Duration,
    ) -> Result<()> {
        let workspace = workspace.clone();
        let deadline =
            now_ms().saturating_add(i64::try_from(delay.as_millis()).unwrap_or(i64::MAX));
        self.write(move |tx| {
            let owner = &workspace.owner;
            observations::require_revision(tx, owner, revision)?;
            if Queue::paused_in(tx, owner)? || !PolicyStore::approves_workspace(tx, &workspace)? {
                return Err(PolicyError::UnavailableChoice);
            }
            let key = serde_json::to_string(&workspace)?;
            for source in source_ids {
                observations::observation_key(owner, &source)?;
                if delay.is_zero() || pending(tx, &workspace, &source)? {
                    clear_retry(tx, &workspace, &source)?;
                    continue;
                }
                tx.execute(
                    "INSERT INTO sync_lookup_retries (workspace, source_id, revision, retry_at_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (workspace, source_id) DO UPDATE
                     SET revision = excluded.revision, retry_at_ms = excluded.retry_at_ms",
                    params![key, source, revision, deadline],
                )?;
            }
            Ok(())
        })
        .await
    }

    /// Save a single account's authorized batch atomically. The caller must
    /// match each response to its request before passing it to the queue.
    pub async fn restore_acceptances(
        &self,
        revision: i64,
        receipts: Vec<LookupAcceptance>,
    ) -> Result<()> {
        let Some(first) = receipts.first() else {
            return Ok(());
        };
        let owner = first.workspace.owner.clone();
        self.write(move |tx| {
            observations::require_revision(tx, &owner, revision)?;
            if Queue::paused_in(tx, &owner)? {
                return Err(PolicyError::UnavailableChoice);
            }
            let mut seen = BTreeSet::new();
            let mut save = tx.prepare(
                "INSERT INTO sync_lookup_receipts
                   (issuer, resource, account_id, destination_id, membership_generation,
                    source_id, activity_sha256, capture_id, source_fingerprint, revision)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (issuer, resource, account_id, source_id, destination_id)
                 DO UPDATE SET membership_generation = excluded.membership_generation,
                    activity_sha256 = excluded.activity_sha256, capture_id = excluded.capture_id,
                    source_fingerprint = excluded.source_fingerprint, revision = excluded.revision,
                    routing_stale = 0",
            )?;
            for receipt in &receipts {
                let workspace = &receipt.workspace;
                if workspace.owner != owner || !PolicyStore::approves_workspace(tx, workspace)? {
                    return Err(PolicyError::UnavailableChoice);
                }
                observations::observation_key(&owner, &receipt.source_id)?;
                if !seen.insert((&workspace.id, &receipt.source_id))
                    || !valid_fingerprint(&receipt.activity_sha256)
                    || !valid_fingerprint(&receipt.source_fingerprint)
                    || receipt.capture_id.is_empty()
                    || receipt.capture_id.len() > 128
                    || !receipt
                        .capture_id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    return Err(PolicyError::InvalidRecord);
                }
                clear_retry(tx, workspace, &receipt.source_id)?;
                if !pending(tx, workspace, &receipt.source_id)? {
                    save.execute(params![
                        owner.issuer,
                        owner.resource,
                        owner.account_id,
                        workspace.id,
                        workspace.membership_generation,
                        receipt.source_id,
                        receipt.activity_sha256,
                        receipt.capture_id,
                        receipt.source_fingerprint,
                        revision
                    ])?;
                }
            }
            Ok(())
        })
        .await
    }
}

fn retry_at(
    tx: &Transaction<'_>,
    workspace: &Workspace,
    source: &str,
    revision: i64,
) -> Result<Option<i64>> {
    Ok(tx.query_row(
        "SELECT retry_at_ms FROM sync_lookup_retries WHERE workspace = ?1 AND source_id = ?2 AND revision = ?3",
        params![serde_json::to_string(workspace)?, source, revision],
        |row| row.get(0),
    ).optional()?)
}

fn clear_retry(tx: &Transaction<'_>, workspace: &Workspace, source: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM sync_lookup_retries WHERE workspace = ?1 AND source_id = ?2",
        params![serde_json::to_string(workspace)?, source],
    )?;
    Ok(())
}

/// A policy edit cannot turn a restored or deferred observation into a new
/// upload. Only fresh discovery can check the current destination again.
pub(super) fn requires_refresh(tx: &Transaction<'_>, owner: &str, source: &str) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_lookup_receipts
            WHERE issuer = json_extract(?1, '$.issuer') AND resource = json_extract(?1, '$.resource')
              AND account_id = json_extract(?1, '$.account_id') AND source_id = ?2)
         OR EXISTS(SELECT 1 FROM sync_lookup_retries WHERE source_id = ?2
            AND json_extract(workspace, '$.owner') = ?1)",
        params![owner, source],
        |row| row.get(0),
    )?)
}

/// A delayed routing turn must not convert an earlier failed read into a
/// lookup miss. A fresh read after the deadline can retry the lookup.
pub(super) fn deferred(
    tx: &Transaction<'_>,
    workspace: &Workspace,
    source: &str,
    revision: i64,
    read_at_ms: i64,
) -> Result<bool> {
    let Some(deadline) = retry_at(tx, workspace, source, revision)? else {
        return Ok(false);
    };
    if deadline <= read_at_ms || pending(tx, workspace, source)? {
        clear_retry(tx, workspace, source)?;
        return Ok(false);
    }
    Ok(true)
}

/// Check again inside the routing transaction. Local work takes precedence
/// even when it appeared after the server answered.
pub(super) fn restored(
    tx: &Transaction<'_>,
    workspace: &Workspace,
    source: &str,
    digest: &str,
    revision: i64,
) -> Result<bool> {
    let owner = &workspace.owner;
    let found: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sync_lookup_receipts
         WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3 AND destination_id = ?4
           AND source_id = ?5 AND membership_generation IS ?6 AND activity_sha256 = ?7
           AND revision = ?8 AND routing_stale = 0)",
        params![
            owner.issuer,
            owner.resource,
            owner.account_id,
            workspace.id,
            source,
            workspace.membership_generation,
            digest,
            revision
        ],
        |row| row.get(0),
    )?;
    Ok(found && !pending(tx, workspace, source)?)
}

fn pending(tx: &Transaction<'_>, workspace: &Workspace, source: &str) -> Result<bool> {
    let owner = &workspace.owner;
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sync_deliveries
         WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3 AND destination_id = ?4
           AND source_id = ?5 AND state IN ('selected','frozen','blocked','recovery_required')
           AND json_extract(CAST(selection AS TEXT), '$.membership_generation') IS ?6)",
        params![
            owner.issuer,
            owner.resource,
            owner.account_id,
            workspace.id,
            source,
            workspace.membership_generation
        ],
        |row| row.get(0),
    )?)
}

fn accepted(
    tx: &Transaction<'_>,
    workspace: &Workspace,
    source: &str,
    time: i64,
    digest: &str,
) -> Result<bool> {
    let owner = &workspace.owner;
    let mut query = tx.prepare(
        "SELECT d.selection FROM sync_deliveries d JOIN sync_delivery_policy p USING (capture_id)
         WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3 AND destination_id = ?4
           AND source_id = ?5 AND state = 'accepted' AND receipt IS NOT NULL AND activity_at_ms = ?6
           AND json_extract(CAST(p.evidence AS TEXT), '$.checkout_scan_version') = ?7",
    )?;
    let mut rows = query.query(params![
        owner.issuer,
        owner.resource,
        owner.account_id,
        workspace.id,
        source,
        time,
        CHECKOUT_SCAN_VERSION
    ])?;
    while let Some(row) = rows.next()? {
        let delivery: Delivery = serde_json::from_slice(
            row.get_ref(0)?
                .as_blob()
                .map_err(|_| PolicyError::InvalidRecord)?,
        )?;
        if delivery.membership_generation == workspace.membership_generation
            && delivery.lookup_digest().as_deref() == Some(digest)
        {
            return Ok(true);
        }
    }
    Ok(false)
}
