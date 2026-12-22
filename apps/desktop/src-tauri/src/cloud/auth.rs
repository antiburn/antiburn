//! First-party wire validation and the OS credential boundary for the desktop engine.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    io::Read,
    sync::{Arc, Mutex},
    time::Duration,
};
use url::Url;

#[cfg(windows)]
mod windows_vault;

const DEFAULT_DEVICE_NAME: &str = "Antiburn Desktop";

/// Returns display metadata for the browser consent page, not a device ID.
/// Run on a blocking worker. The lookup uses local OS settings, not DNS.
pub(super) fn device_name() -> String {
    hostname::get()
        .ok()
        .as_deref()
        .and_then(short_hostname)
        .unwrap_or(DEFAULT_DEVICE_NAME)
        .to_owned()
}

/// Shares only the first hostname segment, and never a domain suffix or IP.
fn short_hostname(hostname: &OsStr) -> Option<&str> {
    let label = hostname.to_str()?.split('.').next()?;
    let bytes = label.as_bytes();
    (bytes.len() <= 63
        && bytes.first()?.is_ascii_alphanumeric()
        && bytes.last()?.is_ascii_alphanumeric()
        && bytes.iter().any(u8::is_ascii_alphabetic)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        && !label.eq_ignore_ascii_case("localhost"))
    .then_some(label)
}
#[cfg(test)]
pub const CAPTURE_SCOPE: &str = "capture:write";
#[cfg(test)]
pub const CAPTURE_AND_SESSION_SCOPE: &str = "capture:write sessions:list sessions:read";
#[cfg(test)]
pub const CAPTURE_SESSION_AND_TEAM_JOIN_SCOPE: &str =
    "capture:write sessions:list sessions:read workspaces:join";
/// CLI read scope plus workspace member listing. Used only in tests.
#[cfg(test)]
pub const CAPTURE_SESSION_AND_MEMBERS_SCOPE: &str =
    "capture:write sessions:list sessions:read members:read";

/// Device actions this version understands. Unknown names never enable a feature.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DeviceAction {
    CaptureWrite,
    SessionList,
    SessionRead,
    MembersRead,
}

/// Actions this release needs for Desktop and its bundled CLI. The server checks workspace permissions separately.
pub(super) const REQUIRED_ACTIONS: &[DeviceAction] = &[
    DeviceAction::CaptureWrite,
    DeviceAction::SessionList,
    DeviceAction::SessionRead,
    DeviceAction::MembersRead,
];

impl DeviceAction {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::CaptureWrite => "capture:write",
            Self::SessionList => "sessions:list",
            Self::SessionRead => "sessions:read",
            Self::MembersRead => "members:read",
        }
    }
}

/// Keep unknown names when comparing grants so refresh cannot widen their scope.
pub(super) fn scope_names(scope: &str) -> Option<BTreeSet<&str>> {
    if !bounded(scope, 256) {
        return None;
    }
    let names: BTreeSet<_> = scope.split_ascii_whitespace().collect();
    (!names.is_empty()
        && names
            .iter()
            .all(|name| name.bytes().all(|b| b.is_ascii_graphic())))
    .then_some(names)
}

fn same_actions(left: &str, right: &str) -> bool {
    scope_names(left).is_some_and(|names| scope_names(right).as_ref() == Some(&names))
}

/// Maximum opaque access lifetime in seconds; refresh does not extend the grant deadline.
pub const MAX_ACCESS_SECONDS: u64 = 900;
/// Maximum initial fixed grant lifetime in seconds.
pub const MAX_GRANT_SECONDS: i64 = 365 * 24 * 60 * 60;

/// Pin canonical service origins. Builds with debug assertions admit literal loopback HTTP.
/// Resource owns request routes; issuer binds callbacks and responses.
/// Neither value can contain a path or trailing slash.
#[derive(Clone)]
pub struct Config {
    pub issuer: String,
    pub resource: String,
    pub authorization: Url,
    /// Device endpoint for exchanging an approval code or rotating credentials.
    pub token: Url,
    pub session: Url,
    pub workspaces: Url,
    workspace_client: Arc<Mutex<Option<WorkspaceClient>>>,
    pub revocation: Url,
    /// Canonical browser dashboard origin. Never send device proof to it.
    pub dashboard: Option<Url>,
}

struct WorkspaceClient {
    endpoint: Url,
    client: reqwest::blocking::Client,
}

impl Config {
    /// Share connections across access requests. Only the request owns the bearer.
    /// A different endpoint must pass the URL and proxy checks again.
    fn workspace_client(&self) -> Result<reqwest::blocking::Client, Failure> {
        let mut cached = self
            .workspace_client
            .lock()
            .map_err(|_| Failure::Unavailable)?;
        if let Some(pool) = cached.as_ref()
            && pool.endpoint == self.workspaces
        {
            return Ok(pool.client.clone());
        }
        let client = client(&self.workspaces)?;
        *cached = Some(WorkspaceClient {
            endpoint: self.workspaces.clone(),
            client: client.clone(),
        });
        Ok(client)
    }

    /// Default both origins to localhost in debug and to Antiburn in release.
    /// Partial or invalid overrides disable authentication.
    pub fn from_build() -> Option<Self> {
        let mut config = Self::from_origins(
            option_env!("ANTIBURN_CLOUD_ISSUER"),
            option_env!("ANTIBURN_CLOUD_RESOURCE"),
        )?;
        config.dashboard = option_env!("ANTIBURN_CLOUD_DASHBOARD").and_then(canonical_origin);
        Some(config)
    }

    /// Keep explicit origins as one complete pair; never fill a missing override.
    fn from_origins(issuer: Option<&str>, resource: Option<&str>) -> Option<Self> {
        match (issuer, resource) {
            (None, None) => {
                let origin = if cfg!(debug_assertions) {
                    "http://localhost:3000"
                } else {
                    "https://api.antiburn.com"
                };
                Self::parse(origin, origin)
            }
            (Some(issuer), Some(resource)) => Self::parse(issuer, resource),
            _ => None,
        }
    }

    /// Reject aliases, credentials, paths, and remote HTTP rather than normalizing authority.
    pub fn parse(issuer: &str, resource: &str) -> Option<Self> {
        canonical_origin(issuer)?;
        let resource_url = canonical_origin(resource)?;
        Some(Self {
            issuer: issuer.to_owned(),
            resource: resource.to_owned(),
            authorization: resource_url.join("devices/authorize/account").ok()?,
            token: resource_url.join("v1/devices/token").ok()?,
            revocation: resource_url.join("v1/devices/grants/current/revoke").ok()?,
            session: resource_url.join("v1/devices/grants/current").ok()?,
            workspaces: resource_url.join("v1/captures/destinations").ok()?,
            workspace_client: Default::default(),
            dashboard: None,
        })
    }
}

/// Accept an exact origin, not a route, a credential, or a redirect target.
pub(super) fn canonical_origin(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    ((url.scheme() == "https" || debug_loopback_http(&url))
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path() == "/"
        && url.origin().ascii_serialization() == value)
        .then_some(url)
}

/// Admit plaintext only for exact loopback hosts when debug assertions are enabled.
fn debug_loopback_http(url: &Url) -> bool {
    cfg!(debug_assertions)
        && url.scheme() == "http"
        && match url.host() {
            Some(url::Host::Domain("localhost")) => true,
            Some(url::Host::Ipv4(address)) => address == std::net::Ipv4Addr::LOCALHOST,
            Some(url::Host::Ipv6(address)) => address == std::net::Ipv6Addr::LOCALHOST,
            _ => false,
        }
}

/// Closed errors safe for renderer state. Never attach tokens or raw provider errors.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Offline,
    /// HTTP dispatch occurred. A replay-safe operation can use this delay. A
    /// refresh also uses it; see [`Failure::permits_refresh_retry`].
    Temporary {
        status: u16,
        retry_after: Option<i64>,
    },
    /// Token exchange failed during connection setup before sending HTTP proof.
    /// Timeouts and failures after dispatch cannot claim that the proof is unused.
    OfflineBeforeSend,
    Rejected,
    InvalidResponse,
    CredentialFailed,
    Cancelled,
    Unavailable,
    ReauthRequired,
}

impl Failure {
    /// Report whether a refresh can send the same request again after a delay.
    ///
    /// These failures do not show whether the service processed the request. The
    /// service accepts a repeat only with the same saved proof and successor. Any
    /// other token request with a spent proof revokes the grant. An authorization
    /// code exchange must not use this rule.
    pub(super) fn permits_refresh_retry(self) -> bool {
        matches!(
            self,
            Self::Offline | Self::OfflineBeforeSend | Self::Temporary { .. } | Self::Unavailable
        )
    }
}

/// Internal account binding plus display metadata; the display name never binds a grant.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub id: String,
    pub display_name: String,
    #[serde(skip)]
    pub avatar_url: Option<String>,
}

/// The kind of a verified workspace or an available destination in its list.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKind {
    Personal,
    Team,
}

/// Destination and display metadata. This is not a grant or upload fallback.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub kind: WorkspaceKind,
}

impl Workspace {
    /// Validate display data before it reaches grant selection or the renderer.
    pub(super) fn valid(&self) -> bool {
        bounded(&self.id, 256) && bounded(&self.name, 256)
    }
}

/// One destination in the server's current eligible list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EligibleWorkspace {
    #[serde(flatten)]
    pub workspace: Workspace,
    /// Opaque membership fence for Team; Personal has no membership generation.
    #[serde(skip_serializing)]
    pub membership_generation: Option<String>,
    /// The Team's verified GitHub organization, if the list has exactly one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) github_organization: Option<GithubOrganization>,
}

/// Verified display identity. It does not prove membership or grant consent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct GithubOrganization {
    subject: String,
    login: String,
}

/// Account session plus the local Personal anchor used by older desktop adapters.
/// The anchor comes from the eligible list, not from the token or session wire.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub user: User,
    pub grant_id: String,
    pub device_name: String,
    pub workspace: Workspace,
    pub resource: String,
    pub scope: String,
    pub iss: String,
    pub expires_at: i64,
    pub access_expires_at: i64,
}

impl Session {
    /// Require live access inside the validated fixed grant deadline.
    pub fn validate(&self, config: &Config, now: i64) -> Result<(), Failure> {
        self.validate_grant(config, now)?;
        if self.access_expires_at <= now || self.access_expires_at > self.expires_at {
            return Err(Failure::InvalidResponse);
        }
        Ok(())
    }

    /// Validate the saved account binding and its local Personal anchor.
    pub fn validate_grant(&self, config: &Config, now: i64) -> Result<(), Failure> {
        if !bounded(&self.user.id, 256)
            || !bounded(&self.user.display_name, 256)
            || !bounded(&self.grant_id, 256)
            || !bounded(&self.device_name, 100)
            || self.workspace.kind != WorkspaceKind::Personal
            || !self.workspace.valid()
            || self.resource != config.resource
            || scope_names(&self.scope).is_none()
            || self.iss != config.issuer
            || self.expires_at <= now
            || self.expires_at > now.saturating_add(MAX_GRANT_SECONDS)
        {
            return Err(Failure::InvalidResponse);
        }
        Ok(())
    }

    /// Check one known action, independently of new actions sent by the service.
    pub(super) fn allows(&self, action: DeviceAction) -> bool {
        scope_names(&self.scope).is_some_and(|names| names.contains(action.name()))
    }

    /// Match the grant ID and fixed deadline exposed to the renderer.
    /// Callers must check account and destination authority separately.
    pub(super) fn matches_grant_identity(&self, grant_id: &str, expires_at: i64) -> bool {
        self.grant_id == grant_id && self.expires_at == expires_at
    }

    pub(super) fn needs_access_update(&self) -> bool {
        REQUIRED_ACTIONS.iter().any(|&action| !self.allows(action))
    }

    /// Pin account grant authority and the local Personal anchor across rotation.
    pub fn same_grant(&self, other: &Self) -> bool {
        self.user.id == other.user.id
            && self.matches_grant_identity(&other.grant_id, other.expires_at)
            && self.workspace.id == other.workspace.id
            && self.workspace.kind == other.workspace.kind
            && self.resource == other.resource
            && same_actions(&self.scope, &other.scope)
            && self.iss == other.iss
    }
}

/// Nonsecret account display data permitted to cross the renderer IPC boundary.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub id: String,
    pub login: String,
    pub avatar_url: Option<String>,
}

impl From<&Session> for Identity {
    fn from(value: &Session) -> Self {
        Self {
            id: value.user.id.clone(),
            login: value.user.display_name.clone(),
            avatar_url: value.user.avatar_url.clone(),
        }
    }
}

/// Reject empty, oversized, or control-bearing wire strings without logging their values.
fn bounded(value: &str, maximum: usize) -> bool {
    !value.is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}

const AVATAR_SCHEME: &str = "https";
const AVATAR_HOST: &str = "avatars.githubusercontent.com";
const AVATAR_PATH_PREFIX: &str = "/u/";

/// Ignore unusable display metadata and request a small image.
fn deserialize_avatar_url<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let value = Box::<RawValue>::deserialize(deserializer)?;
    let avatar_url = serde_json::from_str::<String>(value.get())
        .ok()
        .filter(|value| bounded(value, 2048))
        .and_then(|value| url::Url::parse(&value).ok())
        .filter(|url| {
            url.scheme() == AVATAR_SCHEME
                && url.host_str() == Some(AVATAR_HOST)
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && url
                    .path()
                    .strip_prefix(AVATAR_PATH_PREFIX)
                    .is_some_and(|path| !path.is_empty())
        })
        .map(|mut url| {
            let query = url
                .query_pairs()
                .filter(|(name, _)| name != "s")
                .map(|(name, value)| (name.into_owned(), value.into_owned()))
                .collect::<Vec<_>>();
            url.query_pairs_mut()
                .clear()
                .extend_pairs(query)
                .append_pair("s", "128");
            url.into()
        });
    Ok(avatar_url)
}

/// Parse the wire deadline to UTC seconds; malformed input cannot restore access.
fn deadline(value: &str) -> Result<i64, Failure> {
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map(|value| value.unix_timestamp())
        .map_err(|_| Failure::InvalidResponse)
}

/// Untrusted token response. Decoding is not acceptance; retain bounded refresh
/// proof for cleanup even when another field fails authority validation.
#[derive(Clone, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
    pub token_type: String,
    pub grant_id: String,
    pub user_id: String,
    // Decode old responses only so their bounded refresh proof can be revoked.
    #[serde(rename = "workspace_id", default, deserialize_with = "legacy_claim")]
    pub(super) legacy_workspace_id: bool,
    #[serde(rename = "workspace", default, deserialize_with = "legacy_claim")]
    pub(super) legacy_workspace: bool,
    pub grant_expires_at: String,
    pub scope: String,
    pub resource: String,
    pub iss: String,
}

fn legacy_claim<'de, D: serde::Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(value).map(|_| true)
}

impl Tokens {
    /// Return the fixed grant deadline from the token reply.
    pub(super) fn grant_deadline(&self) -> Result<i64, Failure> {
        deadline(&self.grant_expires_at)
    }

    /// Validate secret bounds and access lifetime before sending any access bearer.
    fn validate_secrets(&self) -> Result<(), Failure> {
        if self.token_type != "Bearer"
            || !bounded(&self.access_token, 16_384)
            || !bounded(&self.refresh_token, 16_384)
            || self.access_token == self.refresh_token
            || !(1..=MAX_ACCESS_SECONDS).contains(&self.expires_in)
        {
            return Err(Failure::InvalidResponse);
        }
        Ok(())
    }

    /// Reject authority outside the pinned first-party resource, issuer, scope, or deadline.
    pub fn validate(&self, config: &Config, now: i64) -> Result<(), Failure> {
        self.validate_secrets()?;
        let expires_at = self.grant_deadline()?;
        if !bounded(&self.grant_id, 256)
            || !bounded(&self.user_id, 256)
            || self.legacy_workspace_id
            || self.legacy_workspace
            || scope_names(&self.scope).is_none()
            || self.resource != config.resource
            || self.iss != config.issuer
            || expires_at <= now
            || expires_at > now.saturating_add(MAX_GRANT_SECONDS)
        {
            return Err(Failure::InvalidResponse);
        }
        Ok(())
    }

    /// Require the independently verified session to confirm every token grant binding.
    pub fn matches_session(&self, session: &AccountSession) -> bool {
        deadline(&session.grant_expires_at).is_ok_and(|expires_at| {
            self.matches_grant_fields(
                &session.grant_id,
                &session.user_id,
                expires_at,
                &session.scope,
                &session.resource,
                &session.iss,
            )
        })
    }

    /// Check a rotation reply against the last verified grant before saving its proof.
    pub(super) fn matches_grant(&self, session: &Session) -> bool {
        self.matches_grant_fields(
            &session.grant_id,
            &session.user.id,
            session.expires_at,
            &session.scope,
            &session.resource,
            &session.iss,
        )
    }

    fn matches_grant_fields(
        &self,
        grant_id: &str,
        user_id: &str,
        expires_at: i64,
        scope: &str,
        resource: &str,
        issuer: &str,
    ) -> bool {
        self.grant_id == grant_id
            && self.user_id == user_id
            && self.grant_deadline() == Ok(expires_at)
            && same_actions(&self.scope, scope)
            && self.resource == resource
            && self.iss == issuer
    }
}

/// Account session wire response. Reject legacy workspace authority claims.
#[derive(Deserialize)]
pub struct AccountSession {
    pub user_id: String,
    pub display_name: Option<String>,
    #[cfg(feature = "analytics")]
    #[serde(skip)]
    pub(super) profile: crate::analytics::identify::Profile,
    #[serde(default, deserialize_with = "deserialize_avatar_url")]
    pub avatar_url: Option<String>,
    pub grant_id: String,
    pub device_name: String,
    pub scope: String,
    pub resource: String,
    pub grant_expires_at: String,
    pub access_expires_at: String,
    pub iss: String,
    #[serde(
        rename = "workspace_id",
        default,
        deserialize_with = "reject_workspace_claim"
    )]
    _legacy_workspace_id: (),
    #[serde(
        rename = "workspace",
        default,
        deserialize_with = "reject_workspace_claim"
    )]
    _legacy_workspace: (),
}

fn reject_workspace_claim<'de, D: serde::Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom("legacy workspace claim"))
}

impl AccountSession {
    /// An access token cannot outlive its grant. Reject a deadline already
    /// expired when the token exchange started.
    pub(super) fn bearer_deadline(&self, started_at: i64) -> Result<i64, Failure> {
        let expires_at = deadline(&self.access_expires_at)?;
        if expires_at <= started_at || expires_at > deadline(&self.grant_expires_at)? {
            return Err(Failure::InvalidResponse);
        }
        Ok(expires_at)
    }

    /// Attach the verified Personal adapter destination. The caller validates the result.
    pub(super) fn with_personal(self, workspace: Workspace) -> Result<Session, Failure> {
        Ok(Session {
            user: User {
                id: self.user_id,
                display_name: self.display_name.unwrap_or_else(|| "Cloud account".into()),
                avatar_url: self.avatar_url,
            },
            grant_id: self.grant_id,
            device_name: self.device_name,
            workspace,
            resource: self.resource,
            scope: self.scope,
            iss: self.iss,
            expires_at: deadline(&self.grant_expires_at)?,
            access_expires_at: deadline(&self.access_expires_at)?,
        })
    }
}

#[cfg(test)]
impl From<Session> for AccountSession {
    fn from(session: Session) -> Self {
        fn format(seconds: i64) -> String {
            time::OffsetDateTime::from_unix_timestamp(seconds)
                .unwrap()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap()
        }
        Self {
            user_id: session.user.id,
            display_name: Some(session.user.display_name),
            #[cfg(feature = "analytics")]
            profile: Default::default(),
            avatar_url: session.user.avatar_url,
            grant_id: session.grant_id,
            device_name: session.device_name,
            scope: session.scope,
            resource: session.resource,
            grant_expires_at: format(session.expires_at),
            access_expires_at: format(session.access_expires_at),
            iss: session.iss,
            _legacy_workspace_id: (),
            _legacy_workspace: (),
        }
    }
}

/// Ephemeral browser proof. Never persist its verifier or restore it after restart.
#[derive(Clone)]
pub struct Attempt {
    pub state: String,
    pub verifier: String,
    pub callback: String,
    pub expires_at: i64,
    pub epoch: String,
    pub generation: u64,
    pub(super) upgrade: Option<AccessUpgrade>,
}

/// Pin a replacement to the grant and account that requested the additional actions.
#[derive(Clone)]
pub(super) struct AccessUpgrade {
    pub grant_id: String,
    pub account_id: String,
    pub requested_scope: String,
}

/// Store verified grant authority and its rotating refresh proof only in the OS vault.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub version: u8,
    #[serde(rename = "generation")]
    pub epoch: String,
    pub issuer: String,
    pub resource: String,
    pub refresh_token: String,
    /// The successor that Desktop chose for a refresh of `refresh_token`. Save it
    /// before the request, and send the same pair until the service gives a result.
    /// `None` means that no refresh is in progress, or that the grant is closed and
    /// Desktop does not send this proof again. Older app versions cannot read a
    /// record that contains this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) next_refresh_token: Option<String>,
    pub session: Session,
    /// Keep the previous credential intact until the new epoch is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) replacement: Option<ReplacementCredential>,
    /// Keep both proofs for logout when neither may restore access.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) logout_only: bool,
}

/// Verified candidate saved alongside the previous credential in the same OS entry.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReplacementCredential {
    #[serde(rename = "generation")]
    pub epoch: String,
    pub refresh_token: String,
    pub session: Session,
}

impl Credential {
    /// Check the saved proof without sending it or requiring a live bearer.
    pub(super) fn has_refresh_proof(&self) -> bool {
        bounded(&self.refresh_token, 16_384)
    }

    /// Select only the committed proof. Keep the other proof for revocation after a crash.
    pub(super) fn for_epoch(mut self, epoch: &str) -> Option<Self> {
        if self.logout_only {
            return None;
        }
        if self.epoch != epoch {
            self.select_replacement(|other| other == epoch);
        }
        (self.epoch == epoch).then_some(self)
    }

    pub(super) fn select_replacement(&mut self, matches: impl FnOnce(&str) -> bool) {
        if let Some(other) = self
            .replacement
            .as_mut()
            .filter(|other| matches(&other.epoch))
        {
            std::mem::swap(&mut self.epoch, &mut other.epoch);
            std::mem::swap(&mut self.refresh_token, &mut other.refresh_token);
            std::mem::swap(&mut self.session, &mut other.session);
            // The successor belongs to the other grant. That grant is now only for
            // logout, which accepts its spent or unspent proof.
            self.next_refresh_token = None;
        }
    }
}

/// Store one engine's rotating refresh credential and logout-only proofs.
///
/// The controller serializes calls and holds the state-directory owner lock.
/// Implementors must use secure storage, replace the whole record on write, and
/// return errors without secrets. A read failure is not an absent credential.
/// A successful write must be durable before it returns. Failed writes must not
/// claim success. Local state selects the generation that can restore access.
/// These synchronous calls require the Cloud blocking-work permit.
pub trait Vault: Send + Sync {
    /// Return absence only for a missing entry; malformed or inaccessible storage is an error.
    fn read(&self) -> Result<Option<Credential>, Failure>;
    /// Delete only when given `None`; deleting an absent credential succeeds.
    fn write(&self, credential: Option<&Credential>) -> Result<(), Failure>;
}

/// OS credential storage bound to the app identifier and state-directory namespace.
/// Use the platform keyring or Windows DPAPI on an admitted blocking worker.
pub struct KeyringVault {
    service: String,
    account: String,
    #[cfg(windows)]
    windows: windows_vault::WindowsVault,
}
impl KeyringVault {
    /// Derive the namespace in memory without opening the keyring during UI setup.
    pub fn new(
        service: String,
        directory: &std::path::Path,
        config: Option<&Config>,
        #[cfg(windows)] state: super::state::StateStore,
    ) -> Self {
        let mut hash = Sha256::new();
        hash.update(directory.as_os_str().as_encoded_bytes());
        if let Some(config) = config {
            hash.update([0]);
            hash.update(&config.issuer);
            hash.update([0]);
            hash.update(&config.resource);
        }
        let account = format!("cloud-grant-{}", URL_SAFE_NO_PAD.encode(hash.finalize()));
        Self {
            #[cfg(windows)]
            windows: windows_vault::WindowsVault::new(state, &service, &account),
            service,
            account,
        }
    }

    fn read_keyring(&self) -> Result<Option<Vec<u8>>, Failure> {
        let entry = keyring::Entry::new(&self.service, &self.account)
            .map_err(|_| Failure::CredentialFailed)?;
        match entry.get_password() {
            Ok(value) => Ok(Some(value.into_bytes())),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(Failure::CredentialFailed),
        }
    }

    fn write_keyring(&self, value: Option<&str>) -> Result<(), Failure> {
        let entry = keyring::Entry::new(&self.service, &self.account)
            .map_err(|_| Failure::CredentialFailed)?;
        match value {
            Some(value) => entry
                .set_password(value)
                .map_err(|_| Failure::CredentialFailed),
            None => match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(_) => Err(Failure::CredentialFailed),
            },
        }
    }
}

impl Vault for KeyringVault {
    fn read(&self) -> Result<Option<Credential>, Failure> {
        #[cfg(windows)]
        let (data, legacy) = match self.windows.read()? {
            Some(data) => {
                self.windows.retire_legacy(|| self.write_keyring(None))?;
                (Some(data), false)
            }
            // A readable or damaged DPAPI file never falls back to an older proof.
            None if self.windows.legacy_allowed()? => (self.read_keyring()?, true),
            None => (None, false),
        };
        #[cfg(not(windows))]
        let data = self.read_keyring()?;
        let Some(data) = data else { return Ok(None) };
        let credential: Credential =
            serde_json::from_slice(&data).map_err(|_| Failure::CredentialFailed)?;
        if credential.version != 1
            || !bounded(&credential.refresh_token, 16_384)
            || credential
                .next_refresh_token
                .as_ref()
                .is_some_and(|next| !bounded(next, 16_384) || *next == credential.refresh_token)
            || credential
                .replacement
                .as_ref()
                .is_some_and(|replacement| !bounded(&replacement.refresh_token, 16_384))
        {
            return Err(Failure::CredentialFailed);
        }
        #[cfg(windows)]
        if legacy {
            // Keep the legacy proof until DPAPI has a durable copy. Do not
            // return the proof for refresh until legacy lookup is closed.
            self.windows.write(Some(&data))?;
            self.windows.retire_legacy(|| self.write_keyring(None))?;
        }
        Ok(Some(credential))
    }

    fn write(&self, credential: Option<&Credential>) -> Result<(), Failure> {
        let value = credential
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| Failure::CredentialFailed)?;
        #[cfg(windows)]
        {
            self.windows.retire_legacy(|| self.write_keyring(None))?;
            self.windows.write(value.as_deref().map(str::as_bytes))
        }
        #[cfg(not(windows))]
        self.write_keyring(value.as_deref())
    }
}

/// Exact first-party JSON proof variants, without cookies or access bearer proof.
#[derive(Serialize)]
#[serde(tag = "grant_type", rename_all = "snake_case")]
pub enum TokenRequest<'a> {
    AuthorizationCode {
        code: &'a str,
        code_verifier: &'a str,
    },
    /// The service makes `next_refresh_token` the successor. It accepts the
    /// identical pair again, so a lost reply does not lose the grant.
    RefreshToken {
        refresh_token: &'a str,
        next_refresh_token: &'a str,
    },
}

/// Closed diagnostic categories contain no service or credential data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExchangeCause {
    ClientSetup,
    Connect,
    Timeout,
    Transport,
    HttpStatus,
    ResponseRead,
    ResponseTooLarge,
    ResponseDecode,
    InvalidRefreshProof,
}

impl ExchangeCause {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::ClientSetup => "client_setup",
            Self::Connect => "connect",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::HttpStatus => "http_status",
            Self::ResponseRead => "response_read",
            Self::ResponseTooLarge => "response_too_large",
            Self::ResponseDecode => "response_decode",
            Self::InvalidRefreshProof => "invalid_refresh_proof",
        }
    }
}

/// Attach bounded diagnostic data without changing authentication failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExchangeDiagnostic {
    pub(super) cause: ExchangeCause,
    pub(super) status: Option<u16>,
}

/// Send the desktop engine's first-party requests without retries or redirects.
///
/// Implementors must bound responses and keep cookies, Origin, and raw errors
/// out of this boundary. Only reads of session and workspace state send access bearer proof. The controller
/// serializes credential operations; transport success does not grant access.
/// Implementors can block only inside admitted Cloud blocking work.
pub trait Transport: Send + Sync {
    /// Return decoded tokens with a bounded refresh proof, even when other fields
    /// are invalid. The engine validates authority and saves rejected proof for
    /// logout. Return `OfflineBeforeSend` only when no HTTP proof was sent.
    /// Send one request per call. The engine schedules another refresh after an
    /// uncertain result and never repeats an authorization code.
    fn exchange(&self, config: &Config, request: &TokenRequest<'_>) -> Result<Tokens, Failure>;
    /// Report safe transport detail when available without changing retry decisions.
    fn exchange_diagnosed(
        &self,
        config: &Config,
        request: &TokenRequest<'_>,
        diagnostic: &mut Option<ExchangeDiagnostic>,
    ) -> Result<Tokens, Failure> {
        *diagnostic = None;
        self.exchange(config, request)
    }

    /// Read current server authority; the engine checks all returned bindings.
    fn session(&self, config: &Config, access: &str) -> Result<AccountSession, Failure>;
    /// Return the current eligible list. A missing route or invalid list is an error.
    fn workspaces(&self, config: &Config, access: &str) -> Result<Vec<EligibleWorkspace>, Failure>;
    /// Return success only for synchronous HTTP 204 confirming this proof's grant.
    fn revoke(&self, config: &Config, refresh: &str) -> Result<(), Failure>;
}

/// Short blocking HTTP transport, used only inside the bounded Cloud worker.
/// The engine's synchronous proof/write ordering stays intact; this is not async HTTP.
pub struct HttpTransport;
/// Check each request URL before attaching proof. Debug loopback HTTP bypasses
/// proxies so plaintext credentials stay on the local connection.
pub(super) fn client(url: &Url) -> Result<reqwest::blocking::Client, Failure> {
    let local_http = debug_loopback_http(url);
    if (url.scheme() != "https" && !local_http)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Failure::Unavailable);
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut builder = reqwest::blocking::Client::builder()
        .https_only(!local_http)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(15));
    let loopback = match url.host() {
        Some(url::Host::Domain("localhost")) => true,
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    };
    if loopback {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|_| Failure::Offline)
}

/// Accept delta seconds or an IMF-fixdate. Reject dates with a wrong weekday.
fn retry_after(value: &str, now: i64) -> Option<i64> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.parse().ok();
    }
    Some(http_timestamp(value)?.saturating_sub(now).max(0))
}

fn http_timestamp(value: &str) -> Option<i64> {
    use time::{OffsetDateTime, format_description::well_known::Rfc2822};

    let date = value.strip_suffix(" GMT")?;
    let timestamp = OffsetDateTime::parse(value, &Rfc2822).ok()?;
    if timestamp.format(&Rfc2822).ok()?.strip_suffix(" +0000")? != date {
        return None;
    }
    Some(timestamp.unix_timestamp())
}

/// Bound successful JSON and map status/read errors to closed safe failures.
fn decode<T: serde::de::DeserializeOwned>(
    response: reqwest::blocking::Response,
) -> Result<T, Failure> {
    decode_diagnosed(response).map_err(|(failure, _)| failure)
}

fn decode_diagnosed<T: serde::de::DeserializeOwned>(
    response: reqwest::blocking::Response,
) -> Result<T, (Failure, ExchangeCause)> {
    let status = response.status();
    if [400, 401, 403].contains(&status.as_u16()) {
        return Err((Failure::Rejected, ExchangeCause::HttpStatus));
    }
    if matches!(status.as_u16(), 408 | 429 | 500..=599) {
        let now = response
            .headers()
            .get(reqwest::header::DATE)
            .and_then(|header| http_timestamp(header.to_str().ok()?))
            .unwrap_or_else(super::now);
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|header| header.to_str().ok())
            .and_then(|value| retry_after(value, now));
        return Err((
            Failure::Temporary {
                status: status.as_u16(),
                retry_after,
            },
            ExchangeCause::HttpStatus,
        ));
    }
    if status != reqwest::StatusCode::OK {
        return Err((Failure::Offline, ExchangeCause::HttpStatus));
    }
    decode_json_diagnosed(response)
}

/// Decode a successful response after the caller checks its HTTP status.
pub(super) fn decode_json<T: serde::de::DeserializeOwned>(
    response: reqwest::blocking::Response,
) -> Result<T, Failure> {
    decode_json_diagnosed(response).map_err(|(failure, _)| failure)
}

fn response_read_cause(error: &std::io::Error) -> ExchangeCause {
    if error.kind() == std::io::ErrorKind::TimedOut
        || error
            .get_ref()
            .and_then(|error| error.downcast_ref::<reqwest::Error>())
            .is_some_and(reqwest::Error::is_timeout)
    {
        ExchangeCause::Timeout
    } else {
        ExchangeCause::ResponseRead
    }
}

fn decode_json_diagnosed<T: serde::de::DeserializeOwned>(
    response: reqwest::blocking::Response,
) -> Result<T, (Failure, ExchangeCause)> {
    let mut bytes = Vec::new();
    response
        .take(65_537)
        .read_to_end(&mut bytes)
        .map_err(|error| (Failure::Offline, response_read_cause(&error)))?;
    if bytes.len() > 65_536 {
        return Err((Failure::InvalidResponse, ExchangeCause::ResponseTooLarge));
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| (Failure::InvalidResponse, ExchangeCause::ResponseDecode))
}

fn exchange_cause(timeout: bool, connect: bool) -> ExchangeCause {
    if timeout {
        ExchangeCause::Timeout
    } else if connect {
        ExchangeCause::Connect
    } else {
        ExchangeCause::Transport
    }
}

/// Report an unused proof only when connection setup failed before HTTP dispatch.
/// Keep timeouts uncertain even when the connector reports them.
/// The transport must keep retries and redirects disabled.
fn exchange_failure(error: reqwest::Error) -> Failure {
    if error.is_connect() && !error.is_timeout() {
        Failure::OfflineBeforeSend
    } else {
        Failure::Offline
    }
}

impl Transport for HttpTransport {
    fn exchange(&self, config: &Config, request: &TokenRequest<'_>) -> Result<Tokens, Failure> {
        let mut diagnostic = None;
        let result = self.exchange_diagnosed(config, request, &mut diagnostic);
        if let Some(ExchangeDiagnostic {
            cause: ExchangeCause::HttpStatus,
            status: Some(status),
        }) = diagnostic
        {
            tracing::debug!(status, "Cloud token exchange failed");
        }
        result
    }

    fn exchange_diagnosed(
        &self,
        config: &Config,
        request: &TokenRequest<'_>,
        diagnostic: &mut Option<ExchangeDiagnostic>,
    ) -> Result<Tokens, Failure> {
        *diagnostic = None;
        let mut fail = |failure, cause, status| {
            *diagnostic = Some(ExchangeDiagnostic { cause, status });
            failure
        };
        let response = client(&config.token)
            .map_err(|failure| {
                let failure = match failure {
                    Failure::Offline => Failure::OfflineBeforeSend,
                    other => other,
                };
                fail(failure, ExchangeCause::ClientSetup, None)
            })?
            .post(config.token.clone())
            .json(request)
            .send()
            .map_err(|error| {
                let cause = exchange_cause(error.is_timeout(), error.is_connect());
                fail(exchange_failure(error), cause, None)
            })?;
        let status = response.status().as_u16();
        let tokens: Tokens = decode_diagnosed(response)
            .map_err(|(failure, cause)| fail(failure, cause, Some(status)))?;
        // Keep usable logout proof until the engine decides whether to accept it.
        if !bounded(&tokens.refresh_token, 16_384) {
            return Err(fail(
                Failure::InvalidResponse,
                ExchangeCause::InvalidRefreshProof,
                Some(status),
            ));
        }
        Ok(tokens)
    }
    fn session(&self, config: &Config, access: &str) -> Result<AccountSession, Failure> {
        let response = client(&config.session)?
            .get(config.session.clone())
            .bearer_auth(access)
            .send()
            .map_err(|_| Failure::Offline)?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(Failure::ReauthRequired);
        }
        // Validate the grant independently. Optional profile data can be
        // malformed or too deeply nested for the profile decoder.
        #[cfg(feature = "analytics")]
        let session = {
            let raw: Box<RawValue> = decode(response)?;
            let mut session: AccountSession =
                serde_json::from_str(raw.get()).map_err(|_| Failure::InvalidResponse)?;
            session.profile = serde_json::from_str(raw.get()).unwrap_or_default();
            session
        };
        #[cfg(not(feature = "analytics"))]
        let session: AccountSession = decode(response)?;
        deadline(&session.grant_expires_at)?;
        deadline(&session.access_expires_at)?;
        Ok(session)
    }
    fn workspaces(&self, config: &Config, access: &str) -> Result<Vec<EligibleWorkspace>, Failure> {
        let response = config
            .workspace_client()?
            .get(config.workspaces.clone())
            .bearer_auth(access)
            .send()
            .map_err(|_| Failure::Offline)?;
        match response.status() {
            reqwest::StatusCode::UNAUTHORIZED => return Err(Failure::ReauthRequired),
            reqwest::StatusCode::BAD_REQUEST => return Err(Failure::InvalidResponse),
            reqwest::StatusCode::NOT_FOUND => return Err(Failure::Unavailable),
            _ => {}
        }
        decode::<WorkspaceResponse>(response)?.try_into()
    }
    fn revoke(&self, config: &Config, refresh: &str) -> Result<(), Failure> {
        let response = client(&config.revocation)?
            .post(config.revocation.clone())
            .json(&serde_json::json!({ "refresh_token": refresh }))
            .send()
            .map_err(|_| Failure::Offline)?;
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            Ok(())
        } else {
            Err(Failure::Offline)
        }
    }
}

#[derive(Deserialize)]
struct WorkspaceResponse {
    workspaces: Vec<WorkspaceEntry>,
}

#[derive(Deserialize)]
struct WorkspaceEntry {
    workspace_id: String,
    name: String,
    #[serde(rename = "type")]
    kind: WorkspaceKind,
    // This field is required, including when its value is null.
    #[serde(deserialize_with = "Option::deserialize")]
    membership_generation: Option<String>,
    identities: Option<Box<RawValue>>,
}

/// Accept a single GitHub account slug without aliases or path components.
pub(super) fn github_organization_slug(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    (bytes.len() <= 39
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        && !value.contains("--"))
    .then(|| value.to_ascii_lowercase())
}

/// Retain one verified GitHub organization on a Team. Other identity kinds do not affect the match.
fn workspace_github_organization(
    kind: &WorkspaceKind,
    value: Option<Box<RawValue>>,
) -> Option<GithubOrganization> {
    if *kind != WorkspaceKind::Team {
        return None;
    }
    #[derive(Deserialize)]
    struct IdentityEntry<'a> {
        provider: String,
        #[serde(borrow)]
        metadata: &'a RawValue,
        #[serde(borrow)]
        authority: Option<&'a RawValue>,
        #[serde(borrow)]
        subject: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct OrganizationMetadata<'a> {
        kind: String,
        #[serde(borrow)]
        login: Option<&'a RawValue>,
    }
    let value = value?;
    let identities = serde_json::from_str::<Vec<&RawValue>>(value.get()).ok()?;
    let mut organizations = identities.into_iter().filter_map(|identity| {
        // Serde accepts arrays for structs. The API requires objects.
        if !identity.get().starts_with('{') {
            return None;
        }
        let entry: IdentityEntry<'_> = serde_json::from_str(identity.get()).ok()?;
        if entry.provider != "github" || !entry.metadata.get().starts_with('{') {
            return None;
        }
        let metadata: OrganizationMetadata<'_> = serde_json::from_str(entry.metadata.get()).ok()?;
        (metadata.kind == "organization").then_some((entry, metadata))
    });
    // Count candidates before validating their display fields.
    let (entry, metadata) = organizations.next()?;
    if organizations.next().is_some() {
        return None;
    }
    let authority: String = serde_json::from_str(entry.authority?.get()).ok()?;
    let subject: String = serde_json::from_str(entry.subject?.get()).ok()?;
    let login: String = serde_json::from_str(metadata.login?.get()).ok()?;
    if authority != "https://github.com" || !bounded(&subject, 256) || subject.trim() != subject {
        return None;
    }
    Some(GithubOrganization {
        subject,
        login: github_organization_slug(&login)?,
    })
}

impl TryFrom<WorkspaceResponse> for Vec<EligibleWorkspace> {
    type Error = Failure;

    fn try_from(response: WorkspaceResponse) -> Result<Self, Failure> {
        if response.workspaces.len() > 100 {
            return Err(Failure::InvalidResponse);
        }
        let mut seen = std::collections::BTreeSet::new();
        response
            .workspaces
            .into_iter()
            .map(|entry| {
                let workspace = Workspace {
                    id: entry.workspace_id,
                    name: entry.name,
                    kind: entry.kind,
                };
                if !workspace.valid()
                    || !workspace.id.bytes().enumerate().all(|(index, byte)| {
                        if matches!(index, 8 | 13 | 18 | 23) {
                            byte == b'-'
                        } else {
                            byte.is_ascii_hexdigit()
                        }
                    })
                    || workspace.id.len() != 36
                    || !seen.insert(workspace.id.to_ascii_lowercase())
                    || !match (&workspace.kind, &entry.membership_generation) {
                        (WorkspaceKind::Personal, None) => true,
                        (WorkspaceKind::Team, Some(value)) => bounded(value, 256),
                        _ => false,
                    }
                {
                    return Err(Failure::InvalidResponse);
                }
                let github_organization =
                    workspace_github_organization(&workspace.kind, entry.identities);
                Ok(EligibleWorkspace {
                    workspace,
                    membership_generation: entry.membership_generation,
                    github_organization,
                })
            })
            .collect()
    }
}

/// Generate independent 32-byte proof or epoch material with OS randomness.
pub fn random() -> Result<String, Failure> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Failure::Unavailable)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Derive the S256 PKCE challenge without exposing the verifier to the browser.
pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A guarded browser result, still subject to pending epoch and generation checks.
pub enum Callback {
    Code(String),
    Cancelled,
}

/// Admit only the exact callback route, Host, state, issuer, and one result.
/// Invalid requests cannot consume an attempt or disclose the expected proof.
pub fn validate_callback(
    target: &str,
    host: &str,
    config: &Config,
    attempt: &Attempt,
    now: i64,
) -> Option<Callback> {
    if target.len() > 8192
        || now >= attempt.expires_at
        || !target.starts_with("/cloud/callback?")
        || target.contains('#')
        || host
            != attempt
                .callback
                .strip_prefix("http://")?
                .strip_suffix("/cloud/callback")?
    {
        return None;
    }
    let query = target.strip_prefix("/cloud/callback?")?;
    let mut fields = std::collections::HashMap::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if !["state", "code", "error", "iss"].contains(&key.as_ref())
            || fields
                .insert(key.into_owned(), value.into_owned())
                .is_some()
        {
            return None;
        }
    }
    if fields.get("state") != Some(&attempt.state)
        || fields.get("iss") != Some(&config.issuer)
        || fields.len() != 3
    {
        return None;
    }
    match (fields.get("code"), fields.get("error")) {
        (Some(code), None)
            if !code.is_empty() && code.len() <= 2048 && !code.chars().any(char::is_control) =>
        {
            Some(Callback::Code(code.clone()))
        }
        (None, Some(error)) if error == "access_denied" => Some(Callback::Cancelled),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
