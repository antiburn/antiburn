//! Build the native source layout for each route in a test-owned directory.

use antiburn_cloud_capture::CaptureSourceKind;
use md5::{Digest, Md5};
use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

pub(super) const PROJECT_TOKEN: &str = "__SYNTHETIC_PROJECT__";
pub(super) const CURSOR_CLI_SESSION_ID: &str = "synthetic-cli-session";
pub(super) const CURSOR_DESKTOP_SESSION_ID: &str = "synthetic-desktop-composer";

/// Build a second Cursor store with a Desktop composer that uses chunked headers.
pub(super) fn materialize_cursor_desktop(package: &Path, root: &Path, project: &Path) -> PathBuf {
    let project = project.to_str().unwrap();
    let user = root.join("cursor-desktop/Cursor/User");
    let source = user.join("workspaceStorage/synthetic-desktop");
    seed_database(
        &package.join("cursor-desktop/workspace.sql"),
        &source.join("state.vscdb"),
        project,
    );
    seed_database(
        &package.join("cursor-desktop/global.sql"),
        &user.join("globalStorage/state.vscdb"),
        project,
    );
    seed_workspace_folder(package, &source, project);
    source
}

/// Return the source root that the provider reader expects. The project must
/// be an existing canonical local path, separate from the provider roots.
pub(super) fn materialize(
    package: &Path,
    root: &Path,
    project: &Path,
    kind: CaptureSourceKind,
) -> PathBuf {
    let project = project.to_str().unwrap();
    let json = serde_json::to_string(project).unwrap();
    let json_project = &json[1..json.len() - 1];
    match kind {
        CaptureSourceKind::ClaudeJsonl => {
            let source = root.join("claude-project");
            copy_source(
                &package.join("claude/projects/synthetic-project"),
                &source,
                json_project,
            );
            source
        }
        CaptureSourceKind::CodexJsonl => {
            let source = root.join("codex/sessions");
            copy_source(&package.join("codex/sessions"), &source, json_project);
            source
        }
        CaptureSourceKind::PiJsonl => {
            let source = root.join("pi");
            copy_source(&package.join("pi"), &source, json_project);
            source
        }
        CaptureSourceKind::OpenCodeSqliteV2 => {
            let source = root.join("opencode.db");
            seed_database(&package.join("opencode/opencode.sql"), &source, project);
            source
        }
        CaptureSourceKind::CursorIdeComposer => {
            let user = root.join("Cursor/User");
            let source = user.join("workspaceStorage/synthetic-workspace");
            seed_database(
                &package.join("cursor-ide/workspace.sql"),
                &source.join("state.vscdb"),
                project,
            );
            seed_database(
                &package.join("cursor-ide/global.sql"),
                &user.join("globalStorage/state.vscdb"),
                project,
            );
            seed_workspace_folder(package, &source, project);
            source
        }
        CaptureSourceKind::CursorCliAgentJsonl => {
            let cursor = root.join(".cursor");
            #[cfg(unix)]
            let project_key = project.strip_prefix('/').unwrap().replace('/', "-");
            #[cfg(windows)]
            let project_key = project.replace([':', '\\'], "-");
            let mut workspace_key = String::with_capacity(32);
            for byte in Md5::digest(project) {
                write!(&mut workspace_key, "{byte:02x}").unwrap();
            }
            let source = cursor.join(format!("projects/{project_key}/agent-transcripts"));
            let transcript = format!("{CURSOR_CLI_SESSION_ID}.jsonl");
            copy_source(
                &package.join("cursor-cli").join(&transcript),
                &source.join(CURSOR_CLI_SESSION_ID).join(transcript),
                json_project,
            );
            copy_source(
                &package.join("cursor-cli/meta.json"),
                &cursor.join(format!(
                    "chats/{workspace_key}/{CURSOR_CLI_SESSION_ID}/meta.json"
                )),
                json_project,
            );
            source
        }
    }
}

fn seed_workspace_folder(package: &Path, directory: &Path, project: &str) {
    #[cfg(windows)]
    let project = {
        let mut uri_path = String::from("/");
        for byte in project.bytes() {
            match byte {
                b'\\' => uri_path.push('/'),
                byte if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') => {
                    uri_path.push(char::from(byte));
                }
                byte => write!(uri_path, "%{byte:02X}").unwrap(),
            }
        }
        uri_path
    };
    let json = serde_json::to_string(&project).unwrap();
    copy_source(
        &package.join("cursor-ide/workspace.json"),
        &directory.join("workspace.json"),
        &json[1..json.len() - 1],
    );
}

fn copy_source(source: &Path, target: &Path, json_project: &str) {
    if source.is_dir() {
        fs::create_dir_all(target).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            copy_source(&entry.path(), &target.join(entry.file_name()), json_project);
        }
    } else {
        let data = fs::read_to_string(source)
            .unwrap()
            .replace(PROJECT_TOKEN, json_project);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, data).unwrap();
    }
}

fn seed_database(script: &Path, database: &Path, project: &str) {
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let sql = fs::read_to_string(script)
        .unwrap()
        .replace(PROJECT_TOKEN, &project.replace('\'', "''"));
    rusqlite::Connection::open(database)
        .unwrap()
        .execute_batch(&sql)
        .unwrap();
}
