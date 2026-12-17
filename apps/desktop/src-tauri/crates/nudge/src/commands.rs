//! Tauri commands the notification webview invokes. Kept in their own module (not
//! at the crate root) so the `#[tauri::command]` helper macros don't collide with
//! their own re-exports under edition-2024 macro hygiene.
//!
//! The app registers each of these in its `generate_handler!` under the
//! `antiburn_nudge::commands::` path (`nudge_action`, `nudge_dismiss`,
//! `nudge_reveal`, `nudge_resize`, `nudge_ready`, `nudge_set_hovered`).

use tauri::State;

use crate::NudgeManager;
use crate::model::{NudgeActionEvent, NudgeActionTarget, NudgeKind};

/// Leave the WebView2 callback before the host opens another window.
#[tauri::command]
pub async fn nudge_action(
    app: tauri::AppHandle,
    nudge_id: String,
    kind: NudgeKind,
    action_id: String,
    target: Option<NudgeActionTarget>,
) -> Result<(), String> {
    use tauri::Manager;

    let (done, mut completion) = tauri::async_runtime::channel(1);
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let manager = handle.state::<NudgeManager>();
        manager.handle_action(
            NudgeActionEvent {
                kind,
                action_id,
                target,
            },
            &nudge_id,
        );
        let _ = done.try_send(());
    })
    .map_err(|error| error.to_string())?;
    completion
        .recv()
        .await
        .ok_or_else(|| "The notification action stopped.".to_owned())
}

/// Invoked by the notification webview to dismiss without acting (close button /
/// timeout).
#[tauri::command]
pub fn nudge_dismiss(manager: State<'_, NudgeManager>, nudge_id: String) {
    manager.dismiss_displayed(&nudge_id);
}

/// Invoked by the notification webview once it has measured its content
/// `height`, so the crate can size + show the window at its final size instead
/// of resizing on screen.
#[tauri::command]
pub fn nudge_reveal(manager: State<'_, NudgeManager>, height: f64, generation: u64) {
    manager.reveal(height, generation);
}

/// Invoked by the notification webview when it remeasures after
/// expanding/collapsing on hover, so the crate can animate the already-visible
/// window to the new height.
#[tauri::command]
pub fn nudge_resize(manager: State<'_, NudgeManager>, height: f64, generation: u64) {
    manager.resize(height, generation);
}

/// Invoked by the notification webview once its `nudge:show` listener is
/// attached, so a nudge emitted before the webview was ready (e.g. right after
/// creation) is re-delivered instead of silently lost.
#[tauri::command]
pub fn nudge_ready(manager: State<'_, NudgeManager>) {
    manager.on_nudge_ready();
}

/// Invoked by the notification webview's `onMouseEnter`/`onMouseLeave` hover
/// handlers, so the mechanism can acquire key-window status only once the
/// user's cursor has genuinely entered the notification (see
/// `NudgeManager::set_hovered`'s doc for why that timing matters).
#[tauri::command]
pub fn nudge_set_hovered(manager: State<'_, NudgeManager>, hovered: bool) {
    manager.set_hovered(hovered);
}
