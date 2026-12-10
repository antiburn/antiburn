use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use portable_pty::PtySize;

use super::{
    DOWN, ENTER, StartupEvent, UP, prompt_is_ready, touch_pty_size, touch_working_dir,
    trust_dialog_key, watch_startup, write_status_when_ready,
};
#[cfg(unix)]
use super::{PtyTouchChild, TouchChild, touch_command};

const WORKSPACE_PATH: &str = "/tmp/antiburn-claude-touch-test";
const MODERN_PROMPT: &str = "────────\n❯ Try \"/help\"\n────────";
const LEGACY_PROMPT: &str = "────────\n> Try \"/help\"\n  ? for shortcuts";

/// Use a root outside the checkout even when `TMPDIR` points into it.
fn fixture_temp_root() -> PathBuf {
    #[cfg(windows)]
    {
        super::touch_temp_root().expect("find the local temporary folder")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/tmp")
    }
}

fn trust_screen(workspace: &str, options: &str) -> String {
    format!(
        "Accessing workspace:\n\n {workspace}\n\n \
         Quick safety check: Is this a project you created or one you trust?\n\
         {options}\nEnter to confirm · Esc to cancel"
    )
}

/// Return the input sent after the watcher reads a finite terminal transcript.
fn input_from_terminal(output: impl Read) -> Vec<u8> {
    let (startup_tx, startup_rx) = mpsc::channel();
    watch_startup(
        output,
        PtySize::default(),
        startup_tx,
        &AtomicBool::new(true),
        Path::new(WORKSPACE_PATH),
    );
    let mut input = Vec::new();
    write_status_when_ready(
        &mut input,
        startup_rx,
        Instant::now() + Duration::from_secs(5),
        |_| {},
    )
    .unwrap();
    input
}

#[test]
fn working_dirs_are_unique_empty_and_removed_on_drop() {
    let root = fixture_temp_root();
    let first = touch_working_dir(&root).expect("create the first touch folder");
    let second = touch_working_dir(&root).expect("create the second touch folder");
    assert_ne!(first.path(), second.path());

    for path in [first.path(), second.path()] {
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(
            name.strip_prefix("antiburn-claude-touch-")
                .is_some_and(|suffix| !suffix.is_empty())
        );
        if let Some(home) = antiburn_local::paths::home_dir() {
            assert_ne!(path, home.as_path());
        }
        assert!(fs::read_dir(path).unwrap().next().is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }

    let first_path = first.path().to_owned();
    let second_path = second.path().to_owned();
    drop(first);
    assert!(!first_path.exists());
    assert!(second_path.is_dir());
    drop(second);
    assert!(!second_path.exists());
}

#[test]
fn temp_root_with_a_git_marker_in_its_parent_is_rejected() {
    let parent = touch_working_dir(&fixture_temp_root()).expect("create a temporary parent");
    let nested_root = touch_working_dir(parent.path()).expect("create a nested temp root");
    let _workspace =
        touch_working_dir(nested_root.path()).expect("accept a temp root outside a repository");

    fs::write(parent.path().join(".git"), b"").expect("write a synthetic Git marker");
    assert!(touch_working_dir(nested_root.path()).is_err());
}

#[test]
fn pty_fits_a_workspace_path_that_would_wrap_at_a_space() {
    let path = format!("/tmp/{} shared folder/workspace", "x".repeat(150));
    let size = touch_pty_size(Path::new(&path));
    assert!(usize::from(size.cols) >= path.len() + 2);
}

#[cfg(unix)]
#[test]
fn unix_launch_guard_enters_the_workspace_or_fails() {
    use std::process::Command;

    let home = touch_working_dir(&fixture_temp_root()).expect("create a synthetic home");
    let workspace = home.path().join("workspace");
    fs::create_dir(&workspace).expect("create the workspace");
    let shell = Path::new("/bin/sh");
    let mut command = touch_command(shell, &workspace);
    // Give the child shell a command in place of the Claude CLI options.
    let argv = command.get_argv_mut();
    let child = argv
        .iter()
        .rposition(|arg| arg == shell.as_os_str())
        .expect("find the child shell");
    argv.truncate(child + 1);
    command.args(["-c", "pwd -P"]);
    let (program, args) = command.get_argv().split_first().unwrap();

    // Start the shell in the fallback folder to exercise the launch guard.
    let run = || {
        Command::new(program)
            .args(args)
            .current_dir(home.path())
            .env_clear()
            .output()
            .expect("run the test command")
    };

    let output = run();
    assert!(output.status.success());
    assert_eq!(
        output.stdout.strip_suffix(b"\n"),
        Some(workspace.as_os_str().as_encoded_bytes())
    );
    fs::remove_dir(&workspace).expect("remove the workspace");
    let output = run();
    assert!(output.status.code().is_some());
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

#[cfg(unix)]
#[test]
fn unix_cleanup_does_not_signal_a_reaped_child() {
    #[derive(Debug)]
    struct ReapedChild;

    impl portable_pty::ChildKiller for ReapedChild {
        fn kill(&mut self) -> io::Result<()> {
            panic!("cleanup must not signal a reaped child");
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(Self)
        }
    }

    impl portable_pty::Child for ReapedChild {
        fn try_wait(&mut self) -> io::Result<Option<portable_pty::ExitStatus>> {
            Err(io::Error::from_raw_os_error(libc::ECHILD))
        }

        fn wait(&mut self) -> io::Result<portable_pty::ExitStatus> {
            panic!("cleanup must not wait for a reaped child");
        }

        fn process_id(&self) -> Option<u32> {
            None
        }
    }

    let mut child = PtyTouchChild {
        child: Some(Box::new(ReapedChild)),
        master: None,
        working_dir: None,
        writer_thread: None,
    };
    child.kill();
}

#[test]
fn trust_key_follows_the_selected_option() {
    for (options, key) in [
        ("❯ No, exit\n  Yes, I trust this folder", DOWN),
        ("  1. Yes, proceed\n❯ 2. No, exit", UP),
        ("❯ 1. Yes, proceed\n  2. No, exit", ENTER),
    ] {
        let screen = trust_screen(WORKSPACE_PATH, options);
        assert_eq!(
            trust_dialog_key(&screen, Path::new(WORKSPACE_PATH)),
            Some(key),
            "{options:?}"
        );
    }
}

#[test]
fn legacy_trust_dialog_requires_the_exact_workspace_path() {
    let screen = format!(
        "Do you trust the files in this folder?\n\n {WORKSPACE_PATH}\n\n \
         Claude Code may read, write, or execute files contained in this directory.\n\n \
         ❯ 1. Yes, proceed\n   2. No, exit\n\n Enter to confirm · Esc to exit"
    );
    assert_eq!(
        trust_dialog_key(&screen, Path::new(WORKSPACE_PATH)),
        Some(ENTER)
    );
    assert_eq!(
        trust_dialog_key(&screen, Path::new("/tmp/other-workspace")),
        None
    );
}

#[test]
fn trust_dialog_requires_both_options_and_one_selection() {
    for options in [
        "❯ No, exit",
        "  No, exit\n  Yes, I trust this folder",
        "❯ No, exit\n❯ Yes, I trust this folder",
    ] {
        let screen = trust_screen(WORKSPACE_PATH, options);
        assert_eq!(
            trust_dialog_key(&screen, Path::new(WORKSPACE_PATH)),
            None,
            "{options:?}"
        );
    }
}

#[test]
fn trust_dialog_requires_the_exact_workspace_path() {
    for (path, key) in [
        ("/tmp/antiburn-claude-touch-other", None),
        ("/tmp/antiburn-claude-touch-test-extra", None),
        ("/tmp/other/antiburn-claude-touch-test", None),
        ("/tmp/antiburn-claude-touch-\ntest", Some(ENTER)),
    ] {
        let screen = trust_screen(path, "  No, exit\n❯ Yes, I trust this folder");
        assert_eq!(
            trust_dialog_key(&screen, Path::new(WORKSPACE_PATH)),
            key,
            "{path:?}"
        );
    }
}

#[test]
fn trust_dialog_rejects_a_path_with_a_replacement_character() {
    let path = format!("{WORKSPACE_PATH}{}", char::REPLACEMENT_CHARACTER);
    let screen = trust_screen(&path, "  No, exit\n❯ Yes, I trust this folder");
    assert_eq!(trust_dialog_key(&screen, Path::new(&path)), None);
}

#[cfg(windows)]
#[test]
fn trust_dialog_accepts_the_windows_path_without_the_verbatim_prefix() {
    for (displayed, expected) in [
        (r"C:\Temp\workspace", r"\\?\C:\Temp\workspace"),
        (
            r"\\server\share\workspace",
            r"\\?\UNC\server\share\workspace",
        ),
    ] {
        let screen = trust_screen(displayed, "  No, exit\n❯ Yes, I trust this folder");
        assert_eq!(trust_dialog_key(&screen, Path::new(expected)), Some(ENTER));
    }
}

#[test]
fn modern_and_legacy_input_prompts_are_ready() {
    for screen in [MODERN_PROMPT, LEGACY_PROMPT] {
        assert!(prompt_is_ready(screen), "{screen:?}");
    }
}

#[test]
fn writer_sends_no_status_when_startup_times_out() {
    let (startup_tx, startup_rx) = mpsc::channel();
    let deadline = Instant::now() + Duration::from_millis(20);
    let mut input = Vec::new();

    write_status_when_ready(&mut input, startup_rx, deadline, |_| {}).unwrap();
    drop(startup_tx);
    assert!(input.is_empty());
    assert!(Instant::now() >= deadline);
}

#[test]
fn writer_ignores_ready_after_the_deadline() {
    let (startup_tx, startup_rx) = mpsc::channel();
    startup_tx.send(StartupEvent::Ready).unwrap();
    let mut input = Vec::new();

    write_status_when_ready(&mut input, startup_rx, Instant::now(), |_| {}).unwrap();
    assert!(input.is_empty());
}

#[test]
fn startup_waits_for_the_selection_change_and_the_complete_prompt() {
    let dialog = trust_screen(WORKSPACE_PATH, "❯ No, exit\n  Yes, I trust this folder")
        .replace('\n', "\r\n");
    let no_selected = || {
        b"Starting Claude Code...\r\n\x1b["
            .as_slice()
            .chain(b"2J\x1b[H".as_slice())
            .chain(dialog.as_bytes())
            .chain(b"\x1b[6;1H".as_slice())
    };
    let selection_in_progress = || no_selected().chain("\x1b[7;1H❯".as_bytes());
    let yes_selected = || {
        selection_in_progress()
            .chain(b"\x1b[6;1H ".as_slice())
            .chain(b"\x1b[8;1H".as_slice())
    };

    // Close each stream before the next redraw. The writer cannot act on a
    // selection or prompt that arrives later.
    assert_eq!(input_from_terminal(no_selected()), b"\x1b[B");
    assert_eq!(input_from_terminal(selection_in_progress()), b"\x1b[B");
    assert_eq!(input_from_terminal(yes_selected()), b"\x1b[B\r");

    let prompt = MODERN_PROMPT.replace('\n', "\r\n");
    let (prompt_start, bottom_rail) = prompt.split_at(prompt.rfind('\n').unwrap() + 1);
    let prompt_in_progress = || {
        yes_selected()
            .chain(b"\x1b[2J\x1b[H".as_slice())
            .chain(prompt_start.as_bytes())
    };
    assert_eq!(input_from_terminal(prompt_in_progress()), b"\x1b[B\r");
    assert_eq!(
        input_from_terminal(prompt_in_progress().chain(bottom_rail.as_bytes())),
        b"\x1b[B\r/status\r"
    );
}

#[test]
fn startup_keeps_the_screen_after_an_interrupted_read() {
    struct InterruptOnce {
        pending: bool,
    }

    impl Read for InterruptOnce {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            if std::mem::take(&mut self.pending) {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(0)
            }
        }
    }

    let prompt = MODERN_PROMPT.replace('\n', "\r\n");
    let marker = prompt.find('❯').unwrap();
    let (before, after) = prompt.as_bytes().split_at(marker + 1);
    let output = before.chain(InterruptOnce { pending: true }).chain(after);
    assert_eq!(input_from_terminal(output), b"/status\r");
}

#[test]
fn startup_recovers_from_invalid_utf8_and_keeps_a_partial_character() {
    let prompt = MODERN_PROMPT.replace('\n', "\r\n");
    let marker = prompt.find('❯').unwrap();
    let (before, after) = prompt.as_bytes().split_at(marker + 1);
    let mut first_read = b"\xff\r\n".to_vec();
    first_read.extend_from_slice(before);

    assert_eq!(
        input_from_terminal(first_read.as_slice().chain(after)),
        b"/status\r"
    );
}
