#!/usr/bin/env bash
set -euo pipefail

profile=${1-dev}
if [[ $# -gt 1 || ( "$profile" != dev && "$profile" != release ) ]]; then
  echo 'Usage: scripts/reset.sh [dev|release]' >&2
  exit 2
fi
if [[ $EUID -eq 0 || -n "${SUDO_UID:-}" ]]; then
  echo 'Reset stopped before deletion. Run scripts/reset.sh without sudo, from the OS login that runs Desktop.' >&2
  exit 1
fi
if [[ ! -t 0 ]]; then
  echo 'Run scripts/reset.sh in an interactive terminal.' >&2
  exit 1
fi
# Python reads code from stdin and confirmation from the original terminal.
python3 - "$profile" "$0" 3<&0 <<'PY'
import errno
import os
import platform
import re
import stat
import subprocess
import sys
from contextlib import ExitStack, contextmanager
from pathlib import Path


def fail(message):
    sys.exit(message)


def stop_before_deletion(error):
    message = error.code if isinstance(error, SystemExit) else "Reset interrupted."
    fail(f"{message}\nReset stopped before deletion. Fix the reported problem, then rerun scripts/reset.sh {profile}.")


def error_name(error):
    return errno.errorcode.get(error.errno, "unknown OS error")


profiles = {
    "dev": ("ai.antiburn.desktop.debug", "antiburn-debug"),
    "release": ("ai.antiburn.desktop", "antiburn"),
}


def root(name, value):
    parts = value.split("/")
    forbidden = {"", ".", ".."} | {identifier for identifier, _ in profiles.values()}
    if (parts[0] or forbidden.intersection(parts[1:])
            or not value or any(ord(c) < 32 for c in value)):
        fail(f"Set {name} to an absolute directory outside Desktop profiles, without empty, . or .. components.")
    return Path(value)


def resolve_home():
    # Some Linux systems link /home to a different directory. Resolve that prefix
    # once, then keep the no-link rule for HOME itself and for storage below it.
    try:
        if configured_home.is_symlink():
            fail("HOME itself must not be a symbolic link.")
        resolved = root("HOME", str(configured_home.resolve(strict=True)))
        if not resolved.is_dir():
            fail("HOME must be an existing directory.")
        return resolved
    except OSError as error:
        fail(f"Could not inspect HOME ({error_name(error)}). Check its path and permissions.")
    except RuntimeError:
        fail("Could not resolve HOME. Check its path for symbolic link loops.")


def macos_storage(library, identifier, log_directory):
    dirs = [library / parent / identifier for parent in (
        "Application Support", "Caches", "Logs", "WebKit", "HTTPStorages")]
    dirs += [library / "Logs" / log_directory,
             library / "Saved Application State" / (identifier + ".savedState")]
    files = [library / "Preferences" / (identifier + ".plist"),
             library / "Cookies" / (identifier + ".binarycookies"),
             library / "HTTPStorages" / (identifier + ".binarycookies")]
    return dirs, files


def confirm_reset(profile, database):
    print("Quit both Desktop profiles and stop any running antiburn CLI commands.")
    print(f"This permanently deletes the {profile} Desktop data, logs, and credentials.")
    print(f"Database: {database}")
    print("Match its folder with Settings > About > Data folder in Desktop.")
    try:
        database.lstat()
    except FileNotFoundError:
        print("The database is already absent. You can still reset the remaining profile data.")
    except OSError as error:
        fail(f"Could not inspect {database} ({error_name(error)}). Check database permissions.")
    with os.fdopen(3, "rb") as terminal:
        print(f'Type "reset {profile}" to continue: ', end="", flush=True)
        return terminal.readline() == f"reset {profile}\n".encode("ascii")


profile = sys.argv[1]
app_id, log_name = profiles[profile]
other_app_id, other_log_name = profiles["release" if profile == "dev" else "dev"]
services = [app_id, app_id + ".typesafe"]
os_name = platform.system()
try:
    configured_home = root("HOME", os.environ.get("HOME", ""))
    home = resolve_home()
    if os_name == "Darwin":
        library = home / "Library"
        dirs, files = macos_storage(library, app_id, log_name)
        legacy_cookie = library / "Cookies" / (app_id + ".binarycookies")
        other_dirs, other_files = macos_storage(library, other_app_id, other_log_name)
    elif os_name == "Linux":
        def xdg(name, default):
            path = root(name, os.environ.get(name) or str(home / default))
            if path == configured_home or configured_home in path.parents:
                return home / path.relative_to(configured_home)
            return path

        xdg_defaults = {
            "XDG_DATA_HOME": ".local/share",
            "XDG_CONFIG_HOME": ".config",
            "XDG_CACHE_HOME": ".cache",
            "XDG_STATE_HOME": ".local/state",
        }
        xdg_roots = {name: xdg(name, default) for name, default in xdg_defaults.items()}
        dirs = [xdg_roots[name] / app_id for name in ("XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME")]
        dirs.append(xdg_roots["XDG_STATE_HOME"] / log_name / "logs")
        files = []
    else:
        fail("Desktop reset requires macOS or Linux.")

    data_directory = dirs[0]
    database = data_directory / (log_name + ".sqlite3")
    confirmed = confirm_reset(profile, database)
except (SystemExit, KeyboardInterrupt) as error:
    stop_before_deletion(error)
if not confirmed:
    print("Reset cancelled.")
    sys.exit(0)

targets = dict.fromkeys(dirs + files)
dir_flags = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY
# Ancestors need search access only. macOS can deny read access to Library/Cookies.
ancestor_flags = os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_SEARCH", os.O_RDONLY)


def target_label(path):
    if os_name == "Darwin":
        return "~/" + str(path.relative_to(home))
    return f"{profile} storage under " + tuple(xdg_roots)[dirs.index(path)]


@contextmanager
def opened(name, flags, parent=None):
    fd = os.open(name, flags, dir_fd=parent)
    try:
        yield fd
    finally:
        os.close(fd)


if sys.platform == "darwin":
    import ctypes
    import struct

    fgetattrlist = ctypes.CDLL(None).fgetattrlist
    fgetattrlist.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_ulong]
    # struct attrlist from sys/attr.h: five attribute groups, requesting only ATTR_DIR_MOUNTSTATUS.
    mount_attrs = struct.pack("=HH5I", 5, 0, 0, 0, 0x4, 0, 0)


def linux_mount_id(fd):
    # st_dev alone cannot distinguish a bind mount from its source.
    with open(f"/proc/self/fdinfo/{fd}", encoding="ascii") as info:
        for line in info:
            if line.startswith("mnt_id:"):
                try:
                    mount = int(line.split()[1])
                except (ValueError, IndexError):
                    break
                if mount > 0:
                    return mount
                break
    fail("Could not identify the mount for Desktop storage.")


def check_mount(fd, expected_mount):
    if sys.platform == "darwin":
        # Darwin reports mount roots, covered directories and automount triggers on the open vnode.
        reply = (ctypes.c_uint32 * 2)()  # result length, mount status flags
        if fgetattrlist(fd, mount_attrs, reply, ctypes.sizeof(reply), 0) or reply[0] != ctypes.sizeof(reply):
            fail("Could not check mounts in Desktop storage.")
        mounted = reply[1] != 0
    else:
        mounted = linux_mount_id(fd) != expected_mount
    if mounted:
        fail("Unmount volumes in or at Desktop storage before resetting.")


def visit(parent, name, expected_mount, remove, expected_type=None):
    mode = os.stat(name, dir_fd=parent, follow_symlinks=False).st_mode
    if expected_type is not None and stat.S_IFMT(mode) != expected_type:
        fail("Unexpected Desktop storage file type or symbolic link.")
    if stat.S_ISDIR(mode):
        with opened(name, dir_flags, parent) as directory:
            check_mount(directory, expected_mount)
            # Keep the checked descriptor open. Never resolve a child's full path again.
            for child in os.listdir(directory):
                visit(directory, child, expected_mount, remove)
        if remove:
            os.rmdir(name, dir_fd=parent)
    else:
        # Linux also permits bind mounts of single files. O_PATH does not read them.
        if sys.platform.startswith("linux"):
            with opened(name, os.O_PATH | os.O_NOFOLLOW, parent) as entry:
                check_mount(entry, expected_mount)
        if remove:
            os.unlink(name, dir_fd=parent)


def walk_target(path, remove):
    with ExitStack() as stack:
        parent = stack.enter_context(opened("/", ancestor_flags))
        parts = path.parent.parts[1:]
        for index, part in enumerate(parts):
            try:
                parent = stack.enter_context(opened(part, ancestor_flags, parent))
            except FileNotFoundError:
                return False
            except PermissionError:
                if os_name == "Darwin" and path == legacy_cookie and index == len(parts) - 1:
                    return None
                raise
        try:
            os.stat(path.name, dir_fd=parent, follow_symlinks=False)
        except FileNotFoundError:
            return False
        except PermissionError:
            if os_name == "Darwin" and path == legacy_cookie:
                return None
            raise
        expected_mount = linux_mount_id(parent) if sys.platform.startswith("linux") else None
        visit(parent, path.name, expected_mount, remove,
              stat.S_IFDIR if path in dirs else stat.S_IFREG)
        return True


def check_target(path, remove):
    action = "remove" if remove else "inspect"
    try:
        return walk_target(path, remove)
    except SystemExit as error:
        fail(f"Could not {action} {target_label(path)}. {error.code}")
    except OSError as error:
        fail(f"Could not {action} {target_label(path)} ({error_name(error)}). Check the path and its permissions.")
    except RecursionError:
        fail(f"Could not {action} {target_label(path)}. The directory tree is too deep.")


def run_tool(args, **options):
    try:
        return subprocess.run(args, check=False, **options)
    except OSError as error:
        fail(f"Could not start {args[0]} ({error_name(error)}). Check that it is installed and executable on PATH.")


def overlaps(path, other):
    return path == other or path in other.parents or other in path.parents


def only_unrelated_fuse_warnings(stderr, target):
    # lsof reads the whole mount table, even for one target. Retain errors for
    # the target and other warnings that could make its reader check incomplete.
    lines = iter(stderr.splitlines())
    for line in lines:
        warning = re.fullmatch(
            rb"lsof: WARNING: can't stat\(\) (?:fuse\.gvfsd-fuse file system (/run/user/[0-9]+/gvfs)"
            rb"|fuse\.portal file system (/run/user/[0-9]+/doc))",
            line,
        )
        if not warning or overlaps(target, Path(os.fsdecode(warning[1] or warning[2]))):
            return False
        if next(lines, b"").strip() != b"Output information may be incomplete.":
            return False
    return True


def check_closed(args, label, target=None):
    result = run_tool(args, capture_output=True)
    # macOS lsof +D can print a matching PID and exit 1 when other files are closed.
    if result.returncode == 0 or result.stdout:
        pids = re.findall(rb"^p?([0-9]+)$", result.stdout, re.MULTILINE)
        processes = f" PIDs: {b', '.join(dict.fromkeys(pids)).decode('ascii')}." if pids else ""
        if target is None:
            fail("Quit both Antiburn Desktop profiles and stop any running antiburn CLI commands before resetting."
                 + processes)
        fail(f"Close Antiburn and other Desktop storage readers before resetting. Storage: {label}." + processes)
    stderr = result.stderr
    if target is not None and os_name == "Linux" and only_unrelated_fuse_warnings(stderr, target):
        stderr = b""
    if result.returncode != 1 or stderr:
        details = f" {stderr.decode(errors='replace').strip()!r}." if stderr else ""
        fail(f"Could not check {label} with {args[0]} (exit {result.returncode})."
             f"{details} Check process and file access.")


def check_app_closed():
    # A running Desktop can reopen storage even when lsof finds no open files.
    # Both profiles and the CLI use this process name.
    check_closed(["pgrep", "-x", "antiburn"], "the antiburn process")


def check_readers(path):
    check_closed(["lsof", "-nP", "-Fp", "+D" if path in dirs else "--", str(path)], target_label(path), path)


def check_storage_boundaries():
    protected = [home / name for name in (
        ".amp", ".antiburn", ".claude", ".cline", ".codeium", ".codex", ".copilot",
        ".cursor", ".gemini", ".kiro", ".omp", ".opencode", ".pi",
    )]
    for name in ("CODEX_HOME", "CLAUDE_CONFIG_DIR", "GEMINI_HOME", "OPENCODE_CONFIG_DIR",
                 "OPENCODE_DATA_DIR", "PI_AGENT_DIR", "PI_CODING_AGENT_DIR", "PI_CONFIG_DIR"):
        if os.environ.get(name):
            protected.append(Path(os.environ[name]))

    for name, default, apps in (
        ("XDG_CONFIG_HOME", ".config", ("antiburn", "opencode")),
        ("XDG_DATA_HOME", ".local/share", ("amp", "devin", "opencode")),
        ("XDG_STATE_HOME", ".local/state", ("opencode",)),
    ):
        bases = {home / default, Path(os.environ.get(name) or home / default)}
        protected.extend(base / app for base in bases for app in apps)

    ide_roots = {home / ".config", dirs[1].parent} if os_name == "Linux" else {home / "Library/Application Support"}
    for base in ide_roots:
        protected.extend(base / app for app in ("Antigravity", "Claude", "Code", "Cursor", "Kiro",
                                                  "Windsurf", "opencode"))
    if os_name == "Darwin":
        protected.extend(other_dirs + other_files)
    else:
        for name, default in xdg_defaults.items():
            for base in {home / default, xdg_roots[name]}:
                protected.append(base / (other_log_name if name == "XDG_STATE_HOME" else other_app_id))
                if name == "XDG_CONFIG_HOME":
                    protected.append(base / "autostart/antiburn.desktop")

    def comparable(path):
        return Path(str(path).casefold()) if os_name == "Darwin" else path

    # A provider can point into a Desktop directory through a symbolic link.
    # Check both the provider path and its destination. Target ancestors must not be links.
    try:
        boundaries = {comparable(p) for path in protected for p in (path.absolute(), path.resolve())}
    except (OSError, RuntimeError):
        fail("Could not resolve a protected storage path. Check provider paths before resetting.")
    for path in targets:
        target = comparable(path)
        if any(overlaps(target, boundary) for boundary in boundaries):
            fail(f"Cannot reset {target_label(path)}. It overlaps provider, shared, or other profile storage.")


def preflight():
    if resolve_home() != home:
        fail("HOME changed during the reset. Check its path and retry.")
    check_storage_boundaries()
    existing = [path for path in targets if check_target(path, remove=False)]
    for suffix in ("", "-wal", "-shm", "-journal"):
        db = database.with_name(database.name + suffix)
        try:
            if not stat.S_ISREG(db.lstat().st_mode):
                fail(f"Unexpected Desktop database file type: {db}. Check for symbolic links.")
        except FileNotFoundError:
            pass
        except OSError as error:
            fail(f"Could not inspect {db} ({error_name(error)}). Check database permissions.")
    check_app_closed()
    for path in existing:
        check_readers(path)
    return existing


def verify_removed():
    cookie_blocked = False
    # A writer could recreate the SQLite database while we check other targets.
    verify_order = [path for path in targets if path != data_directory] + [data_directory]
    for path in verify_order:
        if path == data_directory:
            check_app_closed()
        present = check_target(path, remove=False)
        if present:
            fail(f"Desktop storage still exists after removal: {target_label(path)}. "
                 "Keep Desktop closed and stop any process that can recreate this storage.")
        if present is None:
            cookie_blocked = True
    return cookie_blocked


def dbus_call(destination, path, method, *args):
    result = run_tool(["gdbus", "call", "--session", "--dest", destination, "--object-path", path,
                       "--method", method, *args], capture_output=True)
    return result.stdout.strip() if result.returncode == 0 else b""


def linux_credential_items(owner, service):
    # SearchItems returns object paths only. Reject an unknown reply without
    # showing it or reading any credential values.
    output = dbus_call(owner, "/org/freedesktop/secrets", "org.freedesktop.Secret.Service.SearchItems",
                       f"{{'service': '{service}'}}")
    item = rb"'(?:/[A-Za-z0-9_]+)+'"
    array = rb"(?:@ao \[\]|\[objectpath (" + item + rb"(?:, " + item + rb")*)\])"
    reply = re.fullmatch(rb"\(" + array + rb", " + array + rb"\)", output)
    if not reply:
        fail("Could not check Desktop credentials. Check Secret Service access and retry.")
    unlocked, locked = reply.groups()
    if locked:
        fail("Unlock the Desktop keyring in your password manager and retry.")
    return [path[1:-1].decode("ascii") for path in unlocked.split(b", ")] if unlocked else []


def prepare_linux_credentials():
    name = "org.freedesktop.secrets"
    bus = ("org.freedesktop.DBus", "/org/freedesktop/DBus")
    # Ask the bus to activate the service if it is not running.
    dbus_call(*bus, "org.freedesktop.DBus.StartServiceByName", name, "0")
    # Item paths belong to this service instance. A replacement service can
    # reuse a path, so address the original connection for all reset requests.
    output = dbus_call(*bus, "org.freedesktop.DBus.GetNameOwner", name)
    reply = re.fullmatch(rb"\('(:[A-Za-z0-9_.-]+)',\)", output)
    if not reply:
        fail("Could not check Desktop credentials. Check Secret Service access and retry.")
    owner = reply[1].decode("ascii")
    for service in services:
        linux_credential_items(owner, service)
    return owner


def clear_linux_credentials(owner):
    items = {service: linux_credential_items(owner, service) for service in services}
    for service, paths in items.items():
        for path in paths:
            result = dbus_call(owner, path, "org.freedesktop.Secret.Item.Delete")
            if not result:
                fail("Could not clear Desktop credentials. Check Secret Service access and retry.")
            # Do not invoke a Delete prompt. It would delete the item after
            # the user's wait, outside the reset's reader and mount checks.
            if result != b"(objectpath '/',)":
                fail(f"Secret Service needs confirmation to delete a credential for {service}. "
                     "Remove the matching credential in your password manager and retry.")
    if any(linux_credential_items(owner, service) for service in services):
        fail("Some Desktop credentials remain. Check the Desktop keyring and retry.")


@contextmanager
def macos_reset():
    script = Path(sys.argv[2]).resolve().with_name("reset-macos.swift")
    try:
        process = subprocess.Popen(["swift", str(script), *services], stdin=subprocess.PIPE,
                                   stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0)
    except OSError as error:
        fail(f"Could not start swift ({error_name(error)}). Check that Swift is installed and on PATH.")
    with process:
        macos_reply(process, b"ready", "prepare the Desktop keychain")
        yield process


def macos_reply(process, expected, action):
    try:
        reply = process.stdout.readline()
    except OSError as error:
        fail(f"Could not {action}. Could not read the Swift helper reply ({error_name(error)}).")
    if reply == expected + b"\n":
        return
    if reply.startswith(b"error "):
        fail(reply[6:].decode(errors="replace").strip())
    if not reply:
        process.stdin.close()
        fail(f"Could not {action}. Swift helper exited with status {process.wait()}. "
             "Run swiftc -typecheck scripts/reset-macos.swift to check Swift and the helper.")
    fail(f"Could not {action}. The Swift helper gave an unexpected reply. Check scripts/reset-macos.swift.")


def macos_step(process, command, reply, action):
    try:
        process.stdin.write(command + b"\n")
    except BrokenPipeError:
        # The helper can exit before reading the command. Read its last reply.
        pass
    except OSError as error:
        fail(f"Could not {action}. Could not send the command to the Swift helper ({error_name(error)}).")
    macos_reply(process, reply, action)


def remove_profile(existing, macos, owner):
    deleted = []
    removing = None
    credentials_cleared = False
    preferences_started = False
    try:
        if macos is not None:
            macos_step(macos, b"clear credentials", b"credentials cleared",
                       "clear Desktop credentials")
        else:
            clear_linux_credentials(owner)
        credentials_cleared = True
        check_app_closed()
        for path in existing:
            # This check narrows the window for new readers. It does not lock
            # the target or prevent a reader from opening it during deletion.
            check_readers(path)
            removing = target_label(path)
            if check_target(path, remove=True):
                deleted.append(removing)
            removing = None
        if macos is not None:
            preferences_started = True
            macos_step(macos, b"clear preferences", b"preferences cleared",
                       "clear Desktop preferences")
            macos.stdin.close()
            status = macos.wait()
            if status:
                fail(f"The macOS preferences cleanup did not finish. Swift helper exited with status {status}.")
        return verify_removed()
    except (SystemExit, KeyboardInterrupt) as error:
        print(error.code if isinstance(error, SystemExit) else "Reset interrupted.", file=sys.stderr)
        credential_status = ("Selected Desktop credentials were cleared." if credentials_cleared
                             else "Some selected Desktop credentials may have been removed.")
        print(f"Reset incomplete. {credential_status}", file=sys.stderr)
        if deleted:
            print("Deleted: " + ", ".join(deleted) + ".", file=sys.stderr)
        if removing is not None:
            print(f"Some files in {removing} may already be gone.", file=sys.stderr)
        elif not deleted:
            print("No Desktop files were removed.", file=sys.stderr)
        if macos is not None and not preferences_started:
            print("The macOS preferences cleanup did not run.", file=sys.stderr)
        fail(f"Fix the reported problem, then rerun scripts/reset.sh {profile}.")


with ExitStack() as stack:
    try:
        preflight()
        macos, owner = None, None
        if os_name == "Darwin":
            macos = stack.enter_context(macos_reset())
        else:
            owner = prepare_linux_credentials()
        # Unlock can wait for the user. Check all paths again, including new targets
        # and mounts, before allowing either credential or file deletion.
        existing = preflight()
    except (SystemExit, KeyboardInterrupt) as error:
        stop_before_deletion(error)
    cookie_blocked = remove_profile(existing, macos, owner)

if cookie_blocked:
    print(f"macOS denied access to {target_label(legacy_cookie)}. This legacy cookie may remain. "
          "Check that exact file from a terminal with access.", file=sys.stderr)
    print(f"Deleted the other {profile} Desktop data and credentials.")
else:
    print(f"Deleted the {profile} Desktop data and credentials.")
print(f"Verified that {database} and its SQLite sidecars are absent.")
print(f"Start the {profile} app to run onboarding again.")
PY
