//! Open Desktop screens from operating-system links.
//!
//! Any website can send a link, so a link only navigates. It must not start
//! sign-in, a scan, an upload, or a command. Each accepted link is a named
//! route with an exact form. Logs name the route and never contain the link.
//!
//! The `deep-link` plugin setting in the Tauri configuration owns the scheme.
//! A build without that setting registers no scheme and accepts no link.

use std::time::Instant;

use tauri::{AppHandle, Manager};
use tauri_plugin_deep_link::DeepLinkExt;
use url::Url;

use crate::{LaunchRequest, RepeatedLaunch, main_window};

/// The Settings pane and control that hold the account sign-in button.
const ACCOUNT_CONTROL: &str = "sessions#cloudUpload";

/// A screen that a link can open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AppLink {
    /// `<scheme>://sign-in` shows where to sign in. It does not start sign-in.
    SignIn,
}

impl AppLink {
    const fn as_str(self) -> &'static str {
        match self {
            Self::SignIn => "sign_in",
        }
    }
}

/// Accept only `<scheme>://<route>`, with an optional final slash.
///
/// The full comparison rejects parameters, fragments, user information,
/// ports, and more path parts.
fn parse(link: &Url, scheme: &str) -> Option<AppLink> {
    let route = link.as_str().strip_prefix(scheme)?.strip_prefix("://")?;
    match route.strip_suffix('/').unwrap_or(route) {
        "sign-in" => Some(AppLink::SignIn),
        _ => None,
    }
}

/// Return the scheme that this build registers with the operating system.
fn registered_scheme(app: &AppHandle) -> Option<&str> {
    app.config().plugins.0.get("deep-link")?["desktop"]["schemes"][0].as_str()
}

/// Receive links for the life of the app. Call this once during Tauri setup.
///
/// macOS can deliver the launch link before setup. Windows and Linux deliver
/// it as a process argument. The plugin saves both, so this reads the saved
/// link after it installs the listener.
pub(crate) fn install(app: &AppHandle) {
    let handle = app.clone();
    app.deep_link()
        .on_open_url(move |event| receive(&handle, &event.urls()));
    if let Ok(Some(links)) = app.deep_link().get_current() {
        receive(app, &links);
    }
}

fn receive(app: &AppHandle, links: &[Url]) {
    let Some(scheme) = registered_scheme(app) else {
        return;
    };
    let launch = app.state::<RepeatedLaunch>();
    launch.note_link(Instant::now());
    // One action opens one window, even if it contains more than one link.
    let Some(link) = links.iter().find_map(|link| parse(link, scheme)) else {
        ::tracing::warn!(event = "app_link_rejected");
        return;
    };
    if !launch.open_now(LaunchRequest::Link(link)) {
        return;
    }
    // Tauri holds the plugin lock while it delivers a macOS link, and a new
    // window needs that lock. The task moves the open to a later event-loop turn.
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        main_window::on_main(&app, move |app| open(app, link));
    });
}

/// Return whether these process arguments are a link that the plugin receives.
///
/// The operating system starts a second process for each link on Windows and
/// Linux. That process must not also open the main window. This rule matches
/// the plugin: one argument that has the registered scheme. An invalid link
/// is still a link, so it opens nothing.
pub(crate) fn is_link_launch(app: &AppHandle, arguments: &[String]) -> bool {
    cfg!(any(target_os = "windows", target_os = "linux"))
        && registered_scheme(app).is_some_and(|scheme| has_only_link(arguments, scheme))
}

fn has_only_link(arguments: &[String], scheme: &str) -> bool {
    matches!(arguments, [_, link] if Url::parse(link).is_ok_and(|link| link.scheme() == scheme))
}

/// Open the screen for a link. Call this on the main thread after startup.
pub(crate) fn open(app: &AppHandle, link: AppLink) {
    let AppLink::SignIn = link;
    let onboarding = !crate::onboarding_window::is_completed(app);
    ::tracing::info!(event = "app_link_opened", route = link.as_str(), onboarding);
    // Onboarding has its own sign-in step, so it keeps the current progress.
    let opened = if onboarding {
        crate::onboarding_window::open(app)
    } else {
        crate::settings::open(app, Some(ACCOUNT_CONTROL.to_owned()))
    };
    if let Err(error) = opened {
        ::tracing::warn!(event = "app_link_open_failed", route = link.as_str(), error = %error);
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::analytics::record_app_link_opened(&app, link.as_str(), onboarding);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(link: &str) -> Option<AppLink> {
        parse(&Url::parse(link).unwrap(), "antiburn")
    }

    #[test]
    fn the_sign_in_link_accepts_only_an_optional_final_slash() {
        assert_eq!(parsed("antiburn://sign-in"), Some(AppLink::SignIn));
        assert_eq!(parsed("antiburn://sign-in/"), Some(AppLink::SignIn));
    }

    #[test]
    fn every_other_link_is_rejected() {
        for link in [
            "antiburn://",
            "antiburn:sign-in",
            "antiburn:/sign-in",
            "antiburn:///sign-in",
            "antiburn://sign-in//",
            "antiburn://sign-in/now",
            "antiburn://sign-in?",
            "antiburn://sign-in?start=1",
            "antiburn://sign-in/?start=1",
            "antiburn://sign-in#",
            "antiburn://sign-in#start",
            "antiburn://user@sign-in",
            "antiburn://user:secret@sign-in",
            "antiburn://sign-in:80",
            "antiburn://sign-in.example",
            "antiburn://Sign-In",
            "antiburn://sign%2Din",
            "antiburn://sign_in",
            "antiburn://sign-out",
            "antiburn://settings",
            "antiburn://session/1",
            "antiburn-debug://sign-in",
            "https://sign-in",
        ] {
            assert_eq!(parsed(link), None, "{link}");
        }
    }

    #[test]
    fn each_build_accepts_only_its_own_scheme() {
        let debug = Url::parse("antiburn-debug://sign-in").unwrap();
        assert_eq!(parse(&debug, "antiburn-debug"), Some(AppLink::SignIn));
        assert_eq!(parse(&debug, "antiburn"), None);
        let release = Url::parse("antiburn://sign-in").unwrap();
        assert_eq!(parse(&release, "antiburn-debug"), None);
    }

    #[test]
    fn only_a_single_link_argument_replaces_an_ordinary_second_launch() {
        let launch = |arguments: &[&str]| {
            let arguments = arguments.iter().map(ToString::to_string);
            has_only_link(&arguments.collect::<Vec<_>>(), "antiburn")
        };
        assert!(launch(&["antiburn", "antiburn://sign-in"]));
        assert!(launch(&["antiburn", "antiburn://unknown"]));
        assert!(!launch(&[]));
        assert!(!launch(&["antiburn"]));
        assert!(!launch(&["antiburn", "--background"]));
        assert!(!launch(&["antiburn", "https://example.com"]));
        assert!(!launch(&["antiburn", "antiburn://sign-in", "--other"]));
    }
}
