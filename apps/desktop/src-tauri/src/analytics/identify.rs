//! Only a verified grant can supply identify traits. Keep these types out of
//! credentials, snapshots, logs and queued events.

use serde::Deserialize;
use serde_json::{Value, json};

/// Read optional fields independently of grant validation. A malformed trait
/// must not prevent sign-in. Only an explicit null email clears an address.
#[derive(Default, Deserialize)]
pub(crate) struct Profile {
    #[serde(default, deserialize_with = "present_email")]
    email: Option<Value>,
    #[serde(default)]
    email_verified: Value,
    #[serde(default)]
    email_verified_at: Value,
    #[serde(default)]
    identities: Value,
    #[serde(default)]
    time_zone: Value,
    #[serde(default)]
    time_zone_unset: Value,
    #[serde(default)]
    desktop_approved: Value,
}

fn present_email<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(input).map(Some)
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// Only this allowlist can reach the identify request. Do not derive Debug.
#[derive(PartialEq)]
pub(crate) struct Traits {
    fields: Value,
    discard_pending_zone: bool,
    generation: u64,
}

#[cfg(test)]
impl Traits {
    pub(crate) fn fields(&self) -> &Value {
        &self.fields
    }
}

/// A row ID separates repeated sign-ins even with the same user, installation
/// and visit. Keep one current snapshot for retries and change detection.
struct Active {
    user: String,
    traits: Traits,
    delivery: Delivery,
}

/// Only a queued snapshot can enrich a request. Check the IDs captured at
/// verification, not a potentially newer binding read from the store.
enum Delivery {
    Queued {
        row: i64,
        installation: String,
        session: String,
    },
    Delivered,
    RetryOnVerification,
}

struct Session {
    generation: u64,
    active: Option<Active>,
}

static CURRENT: std::sync::Mutex<Session> = std::sync::Mutex::new(Session {
    generation: 0,
    active: None,
});

fn current() -> std::sync::MutexGuard<'static, Session> {
    CURRENT.lock().unwrap_or_else(|p| p.into_inner())
}

/// Retire traits at the account fence, before logout can wait for the vault.
/// An observer that already passed its Cloud check cannot restore them.
pub(crate) fn end_session() {
    // Share the first-poll fence with delivery. A request selected before
    // logout must either start before this transition or carry IDs only.
    let _transition = super::lock_settings_transition();
    let mut session = current();
    session.generation += 1;
    session.active = None;
}

/// Call under the lifecycle lock, including when the binding becomes uncertain.
pub(super) fn clear() {
    current().active = None;
}

/// Ignore a verification result if logout overtook its observer.
pub(super) fn stale(traits: &Traits) -> bool {
    traits.generation != current().generation
}

/// Preserve unsent updates across partial responses for this binding only.
/// A replacement address must never inherit the previous address's verification.
/// The caller holds the lifecycle lock, including through the queue write.
pub(super) fn refresh(
    user: &str,
    mut traits: Traits,
    pending: impl FnOnce(i64) -> anyhow::Result<bool>,
    enqueue: impl FnOnce() -> anyhow::Result<(i64, String, String)>,
) -> anyhow::Result<bool> {
    let previous = current().active.take().filter(|a| a.user == user);
    if let Some(active) = &previous {
        let fields = traits.fields.as_object_mut().expect("allowlisted fields");
        let known = active
            .traits
            .fields
            .as_object()
            .expect("allowlisted fields");
        if matches!(active.delivery, Delivery::Delivered) {
            // Compare only with the most recent delivery. Do not retain older
            // profile history or resend it to fill gaps in a partial update.
            if fields
                .iter()
                .all(|(key, value)| known.get(key) == Some(value))
            {
                current().active = previous;
                return Ok(false);
            }
        } else {
            let replace_email =
                fields.contains_key("email") && fields.get("email") != known.get("email");
            for (key, value) in known {
                if (replace_email && key.starts_with("email"))
                    || (traits.discard_pending_zone && key == "timezone")
                {
                    continue;
                }
                fields.entry(key).or_insert_with(|| value.clone());
            }
            if fields == known
                && let Delivery::Queued { row, .. } = active.delivery
            {
                // A missing row that was never acknowledged exhausted its
                // attempts or was evicted. Retry only on verified refresh.
                let exists = pending(row);
                if !matches!(exists, Ok(false)) {
                    current().active = previous;
                    return exists.map(|_| false);
                }
            }
        }
    }
    if traits
        .fields
        .as_object()
        .is_some_and(|fields| fields.is_empty())
    {
        return Ok(false);
    }
    // Never admit the old row with superseded details if the new write fails.
    let mut next = Active {
        user: user.to_owned(),
        traits,
        delivery: Delivery::RetryOnVerification,
    };
    let result = enqueue().map(|(row, installation, session)| {
        next.delivery = Delivery::Queued {
            row,
            installation,
            session,
        };
        true
    });
    current().active = Some(next);
    result
}

/// A late success must not acknowledge another session's replacement row.
pub(super) fn delivered(rows: &[i64]) {
    if let Some(active) = current().active.as_mut()
        && let Delivery::Queued { row, .. } = active.delivery
        && rows.contains(&row)
    {
        active.delivery = Delivery::Delivered;
    }
}

/// Commit the in-memory snapshot only after the ID-only row commits.
pub(super) fn remember(
    row: i64,
    user: &str,
    installation: String,
    session: String,
    traits: Traits,
) {
    let mut state = current();
    if state.generation != traits.generation {
        return;
    }
    state.active = Some(Active {
        user: user.to_owned(),
        delivery: Delivery::Queued {
            row,
            installation,
            session,
        },
        traits,
    });
}

/// Caller holds the lifecycle lock until the first poll of the HTTP request.
pub(super) fn body(row: i64, mut ids: Value) -> String {
    if let Some(active) = current().active.as_ref()
        && let Delivery::Queued {
            row: queued,
            installation,
            session,
        } = &active.delivery
        && *queued == row
        && ids["userId"] == active.user
        && ids["anonymousId"] == *installation
        && ids["sessionId"] == *session
        && active
            .traits
            .fields
            .as_object()
            .is_some_and(|fields| !fields.is_empty())
    {
        ids["traits"] = active.traits.fields.clone();
    }
    ids.to_string()
}

impl Profile {
    /// Use the wire name before Settings substitutes a display label.
    pub(crate) fn traits(&self, display_name: Option<&str>) -> Traits {
        let mut traits = json!({});
        if let Some(name) = display_name.map(str::trim).filter(|s| !s.is_empty()) {
            traits["name"] = json!(name);
        }
        if self.email == Some(Value::Null) {
            traits["email"] = Value::Null;
            traits["email_verified"] = json!(false);
            traits["email_verified_at"] = Value::Null;
        } else if let Some(email) = self.email.as_ref().and_then(text) {
            traits["email"] = json!(email);
            if let Some(verified) = self.email_verified.as_bool() {
                traits["email_verified"] = json!(verified);
                if !verified {
                    traits["email_verified_at"] = Value::Null;
                } else if let Some(timestamp) = text(&self.email_verified_at)
                    && time::OffsetDateTime::parse(
                        timestamp,
                        &time::format_description::well_known::Rfc3339,
                    )
                    .is_ok()
                {
                    traits["email_verified_at"] = json!(timestamp);
                }
            }
        }
        if let Some(username) = text(&self.identities["github"]["username"]) {
            traits["identity_github"] = json!(username);
        }
        if self.time_zone_unset == Value::Bool(false)
            && let Some(zone) = text(&self.time_zone)
        {
            traits["timezone"] = json!(zone);
        }
        if let Some(approved) = self.desktop_approved.as_bool() {
            traits["desktop_approved"] = json!(approved);
        }
        Traits {
            fields: traits,
            discard_pending_zone: self.time_zone_unset == Value::Bool(true)
                || (!self.time_zone.is_null() && self.time_zone_unset != Value::Bool(false)),
            generation: current().generation,
        }
    }
}
