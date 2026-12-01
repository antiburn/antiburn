//! Check the current account grant and fetch a read-only token for the CLI.
//! This module is private to the engine so no caller can bypass these checks.

use super::{AccessRequest, Engine, RequestAuthority, SharedEngine};
use crate::cloud::AuthStatus;
use crate::cloud::auth::{self, Config, DeviceAction, Failure, WorkspaceKind};
use reqwest::StatusCode;
use serde::Deserialize;

/// Return only the three fields that the private broker can send to the CLI.
type DeviceGrant = (String, String, String);

impl Engine {
    fn cli_access(&mut self, current: &dyn Fn() -> bool) -> Result<AccessRequest, Failure> {
        if !current() {
            return Err(Failure::Cancelled);
        }
        if let Err(error) = self.refresh((self.clock)(), current) {
            self.status = error.into();
            return Err(error);
        }
        if !current() {
            return Err(Failure::Cancelled);
        }
        let request = self.access_request()?;
        let session = &request.access.session;
        if !(session.allows(DeviceAction::SessionList) || session.allows(DeviceAction::SessionRead))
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
            self.access = None;
            self.status = AuthStatus::ReauthRequired;
            return Err(Failure::ReauthRequired);
        }
        Ok((
            request.config.resource.clone(),
            result?,
            request.access.session.workspace.id.clone(),
        ))
    }

    #[cfg(test)]
    fn cli_device_session(&mut self, current: &dyn Fn() -> bool) -> Result<DeviceGrant, Failure> {
        let request = self.cli_access(current)?;
        let result = read_token(&request.config, &request.access.token);
        self.finish_cli_device_session(&request, current, result)
    }
}

impl SharedEngine<'_> {
    /// Keep full device proof inside Desktop. Send only a derived read token and
    /// discard it if the account changed while the request was in flight.
    pub(in crate::cloud) fn cli_device_session(
        &mut self,
        current: &dyn Fn() -> bool,
    ) -> Result<DeviceGrant, Failure> {
        let generation = self.expected_generation();
        let request = self.with_engine_mut(|engine| {
            if engine.generation != generation {
                return Err(Failure::Cancelled);
            }
            engine.cli_access(current)
        })??;
        if !current() {
            return Err(Failure::Cancelled);
        }
        let result = read_token(&request.config, &request.access.token);
        self.with_engine_mut(|engine| engine.finish_cli_device_session(&request, current, result))?
    }
}

/// Keep the device bearer on the resource origin and reject unusable replies.
fn read_token(config: &Config, access: &str) -> Result<String, Failure> {
    let url = config
        .session
        .join("/v1/devices/grants/current/read-token")
        .map_err(|_| Failure::Unavailable)?;
    let response = auth::client(&url)?
        .post(url)
        .bearer_auth(access)
        .send()
        .map_err(|_| Failure::Offline)?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::UNAUTHORIZED => return Err(Failure::ReauthRequired),
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => return Err(Failure::Unavailable),
        _ => return Err(Failure::Offline),
    }
    #[derive(Deserialize)]
    struct ReadToken {
        access_token: String,
    }
    let ReadToken { access_token } = auth::decode_json(response)?;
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
