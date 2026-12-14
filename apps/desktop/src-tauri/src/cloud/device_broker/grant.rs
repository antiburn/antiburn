//! Check the current account grant and fetch a delegated token for the CLI.
//! This module is private to the engine so no caller can bypass these checks.
//! Full device proof never leaves Desktop. A delegated child cannot mint or
//! refresh, and `capture:write` on the shared grant never authorizes CLI writes.

use super::{AccessRequest, Engine, RequestAuthority, SharedEngine};
use crate::cloud::auth::{self, DeviceAction, Failure, WorkspaceKind};
use crate::cloud::device_broker::ReadScope;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};

/// Return only the three fields that the private broker can send to the CLI.
type DeviceGrant = (String, String, String);

impl ReadScope {
    pub(in crate::cloud) fn actions(self) -> &'static [DeviceAction] {
        match self {
            Self::Sessions | Self::AuthorSearch => {
                &[DeviceAction::SessionList, DeviceAction::SessionRead]
            }
            Self::Members => &[DeviceAction::MembersRead],
        }
    }
}

/// Canonical delegated-token mint. Replaces any read-only variant route.
const TOKEN_PATH: &str = "/v1/devices/grants/current/token";

impl Engine {
    fn cli_access(
        &mut self,
        scope: ReadScope,
        current: &dyn Fn() -> bool,
    ) -> Result<AccessRequest, Failure> {
        if !current() {
            return Err(Failure::Cancelled);
        }
        self.refresh((self.clock)(), current)?;
        if !current() {
            return Err(Failure::Cancelled);
        }
        let request = self.access_request()?;
        let session = &request.access.session;
        // The shared grant must already include every action this read scope requires.
        // `delegated_token` adds the optional `members:read` action only for
        // `ReadScope::AuthorSearch` when the parent grant allows it.
        // Desktop never requests missing actions automatically.
        if !cli_scope_present(session, scope.actions())
            || session.workspace.kind != WorkspaceKind::Personal
        {
            return Err(Failure::Unavailable);
        }
        Ok(request)
    }

    fn finish_cli_device_session(
        &mut self,
        request: &AccessRequest,
        current: &dyn Fn() -> bool,
        result: Result<String, Failure>,
    ) -> Result<DeviceGrant, Failure> {
        if !current() || !self.request_current(request) {
            return Err(Failure::Cancelled);
        }
        if matches!(result, Err(Failure::ReauthRequired)) {
            // A mint 401 rejects the bearer. The next request refreshes the saved
            // grant and reports whether the user needs to sign in again.
            self.reject_bearer(request.generation, &request.access.token);
            return Err(Failure::Offline);
        }
        Ok((
            request.config.resource.clone(),
            result?,
            request.access.session.workspace.id.clone(),
        ))
    }

    #[cfg(test)]
    fn cli_device_session(
        &mut self,
        scope: ReadScope,
        current: &dyn Fn() -> bool,
    ) -> Result<DeviceGrant, Failure> {
        let request = self.cli_access(scope, current)?;
        let result = delegated_token(&request, scope);
        self.finish_cli_device_session(&request, current, result)
    }
}

impl SharedEngine<'_> {
    /// Keep full device proof inside Desktop. Send only a derived delegated
    /// token and discard it if the account changed while the request was in
    /// flight. The child cannot mint or refresh. Resource and admission binding
    /// are unchanged.
    pub(in crate::cloud) fn cli_device_session(
        &mut self,
        scope: ReadScope,
        current: &dyn Fn() -> bool,
    ) -> Result<DeviceGrant, Failure> {
        let generation = self.expected_generation();
        let request = self.with_engine_mut(|engine| {
            if engine.generation != generation {
                return Err(Failure::Cancelled);
            }
            engine.cli_access(scope, current)
        })??;
        if !current() {
            return Err(Failure::Cancelled);
        }
        let result = delegated_token(&request, scope);
        self.with_engine_mut(|engine| engine.finish_cli_device_session(&request, current, result))?
    }
}

/// Confirm every requested scope is already on the shared grant. No upgrade.
fn cli_scope_present(session: &auth::Session, required: &[DeviceAction]) -> bool {
    required.iter().all(|&action| session.allows(action))
}

/// Keep the device bearer on the resource origin, request an explicit
/// CLI-only scope set, require an exact `scope` echo, and reject unusable
/// replies. The child cannot mint or refresh; no fallback, no automatic
/// upgrade, no read/write class split.
fn delegated_token(request: &AccessRequest, scope: ReadScope) -> Result<String, Failure> {
    let config = &request.config;
    let access = request.access.token.as_str();
    let mut requested: std::collections::BTreeSet<&str> = scope
        .actions()
        .iter()
        .map(|&action| action.name())
        .collect();
    // A parent without directory access can still search. Cloud decides whether
    // the requested author filter applies in the selected workspace.
    if scope == ReadScope::AuthorSearch && request.access.session.allows(DeviceAction::MembersRead)
    {
        requested.insert(DeviceAction::MembersRead.name());
    }
    let scope_field = requested.iter().copied().collect::<Vec<_>>().join(" ");
    let url = config
        .session
        .join(TOKEN_PATH)
        .map_err(|_| Failure::Unavailable)?;
    #[derive(Serialize)]
    struct ScopeRequest<'a> {
        scope: &'a str,
    }
    let response = auth::client(&url)?
        .post(url)
        .bearer_auth(access)
        .json(&ScopeRequest {
            scope: &scope_field,
        })
        .send()
        .map_err(|_| Failure::Offline)?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::UNAUTHORIZED => return Err(Failure::ReauthRequired),
        StatusCode::FORBIDDEN => return Err(Failure::Rejected),
        StatusCode::NOT_FOUND => return Err(Failure::Unavailable),
        _ => return Err(Failure::Offline),
    }
    #[derive(Deserialize)]
    struct DelegatedToken {
        access_token: String,
        // Exact echo of the requested scope set is required. Missing echo,
        // including from an older server, is a failure.
        scope: String,
    }
    let DelegatedToken {
        access_token,
        scope: echoed_scope,
    } = auth::decode_json(response)?;
    // `scope_names` returns None on malformed input; a None echo is a failure.
    let echoed = auth::scope_names(&echoed_scope).ok_or(Failure::InvalidResponse)?;
    if echoed != requested {
        return Err(Failure::InvalidResponse);
    }
    if access_token == access
        || access_token.is_empty()
        || access_token.len() > 16_384
        || !access_token.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(Failure::InvalidResponse);
    }
    Ok(access_token)
}

#[cfg(test)]
#[path = "../tests/device_broker_grant_tests.rs"]
mod tests;
