//! Render fixed browser feedback without using any values from the request.

use std::sync::LazyLock;

use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

use crate::cloud::auth::Callback;

const STYLE: &str = include_str!("../../../../src/onboarding/cloud-loopback.css");
const SCRIPT: &str = include_str!("../../../../src/onboarding/cloud-loopback.js");
const WORDMARK: &str = include_str!("../../../../src/assets/antiburn-wordmark.svg");
static STYLE_SOURCE: LazyLock<String> = LazyLock::new(|| source(STYLE));
static SCRIPT_SOURCE: LazyLock<String> = LazyLock::new(|| source(SCRIPT));

/// HTML normalizes CRLF before browsers check an inline hash.
fn source(text: &str) -> String {
    STANDARD.encode(Sha256::digest(text.replace("\r\n", "\n")))
}

/// Report the browser result only. The app still has to exchange a valid code.
/// `update` is true when the attempt widens an existing device grant.
pub(super) fn response(callback: Option<&Callback>, update: bool) -> String {
    let (status, title, detail, next) = match (callback, update) {
        (Some(Callback::Code(_)), false) => (
            "200 OK",
            "Sign-in approved",
            "Antiburn Desktop is signing you in.",
            "You can close this tab and return to the app.",
        ),
        (Some(Callback::Code(_)), true) => (
            "200 OK",
            "Access update approved",
            "Antiburn Desktop is saving the new access.",
            "You can close this tab and return to the app.",
        ),
        (Some(Callback::Cancelled), false) => (
            "200 OK",
            "Device not connected",
            "You cancelled device setup.",
            "Return to the app if you want to sign in again.",
        ),
        (Some(Callback::Cancelled), true) => (
            "200 OK",
            "Access not changed",
            "Antiburn Desktop keeps its current access.",
            "Return to the app if you want to try again.",
        ),
        (None, false) => (
            "400 Bad Request",
            "Could not finish sign-in",
            "Antiburn Desktop is waiting for a different link.",
            "In the app, select Cancel sign-in, then sign in again.",
        ),
        (None, true) => (
            "400 Bad Request",
            "Could not update access",
            "Antiburn Desktop is waiting for a different link.",
            "In the app, select Cancel access update, then start again.",
        ),
    };
    // Only an approved result gets the decoration. Other results allow no script.
    let (backdrop, script, script_policy) = if matches!(callback, Some(Callback::Code(_))) {
        (
            r#"<div class="embers" aria-hidden="true"><canvas></canvas></div>"#,
            format!("<script>{SCRIPT}</script>"),
            format!("; script-src 'sha256-{}'", *SCRIPT_SOURCE),
        )
    } else {
        ("", String::new(), String::new())
    };
    let body = format!(
        r#"<!doctype html>
        <html lang="en"><head><meta charset="utf-8">
        <meta name="viewport" content="width=device-width, initial-scale=1">
        <title>{title} | Antiburn</title><style>{STYLE}</style></head>
        <body>{backdrop}<header>{WORDMARK}</header>
        <main><h1 tabindex="-1" autofocus>{title}</h1><p>{detail}</p><p class="next">{next}</p>
        </main>{script}</body></html>"#
    );
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; style-src 'sha256-{}'{script_policy}\r\n\
         X-Content-Type-Options: nosniff\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        *STYLE_SOURCE,
        body.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback_reports_only_the_browser_step_and_loads_no_assets() {
        let code = Callback::Code("synthetic-callback-code".into());
        for (input, update, status, heading) in [
            (Some(&code), false, "200 OK", "Sign-in approved"),
            (Some(&code), true, "200 OK", "Access update approved"),
            (
                Some(&Callback::Cancelled),
                false,
                "200 OK",
                "Device not connected",
            ),
            (
                Some(&Callback::Cancelled),
                true,
                "200 OK",
                "Access not changed",
            ),
            (None, false, "400 Bad Request", "Could not finish sign-in"),
            (None, true, "400 Bad Request", "Could not update access"),
        ] {
            let reply = response(input, update);
            let approved = matches!(input, Some(Callback::Code(_)));
            let script_policy = if approved {
                format!("; script-src 'sha256-{}'", *SCRIPT_SOURCE)
            } else {
                String::new()
            };
            let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with(&format!("HTTP/1.1 {status}\r\n")));
            assert!(headers.contains("\r\nContent-Type: text/html; charset=utf-8\r\n"));
            assert!(headers.contains("\r\nCache-Control: no-store\r\n"));
            assert!(headers.contains("\r\nReferrer-Policy: no-referrer\r\n"));
            assert!(headers.contains(&format!(
                "\r\nContent-Security-Policy: default-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; style-src 'sha256-{}'{script_policy}\r\n",
                *STYLE_SOURCE
            )));
            assert!(headers.ends_with(&format!("\r\nContent-Length: {}", body.len())));
            assert!(body.contains(&format!("<title>{heading} | Antiburn</title>")));
            assert!(body.contains(&format!(r#"<h1 tabindex="-1" autofocus>{heading}</h1>"#)));
            assert!(body.contains(match input {
                Some(Callback::Code(_)) => "You can close this tab and return to the app.",
                Some(Callback::Cancelled) => "Return to the app if",
                None => "In the app, select Cancel",
            }));
            assert!(body.contains(&format!("<style>{STYLE}</style>")));
            assert!(!body.contains("synthetic-callback-code"));
            assert_eq!(
                body.contains(&format!("<script>{SCRIPT}</script>")),
                approved
            );
            assert_eq!(body.matches("<script").count(), usize::from(approved));
            assert_eq!(body.matches("</script").count(), usize::from(approved));
            for tag in ["<link", "<img", "<form", "<a "] {
                assert!(!body.contains(tag), "{tag}");
            }
        }
    }
}
