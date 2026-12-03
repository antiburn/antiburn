#!/usr/bin/env bash
set -euo pipefail

profile=${1-dev}
if [[ $# -gt 1 || ( "$profile" != dev && "$profile" != release ) ]]; then
  echo 'Usage: scripts/reset.sh [dev|release]' >&2
  exit 2
fi
if [[ ! -t 0 ]]; then
  echo 'Run scripts/reset.sh in an interactive terminal.' >&2
  exit 1
fi
echo "Quit Desktop first. This permanently deletes the $profile Desktop data, logs, and credentials."
printf 'Type "reset %s" to continue: ' "$profile"
if ! IFS= read -r answer || [[ "$answer" != "reset $profile" ]]; then
  echo 'Reset cancelled.'
  exit 0
fi

python3 - "$profile" <<'PY'
import errno
import os
import platform
import stat
import subprocess
import sys
from contextlib import contextmanager, ExitStack
from pathlib import Path


def fail(message):
    sys.exit(message)


def root(value):
    parts = value.split("/")
    if (parts[0] or any(p in ("", ".", "..", "ai.antiburn.desktop.debug", "ai.antiburn.desktop")
                        for p in parts[1:])
            or not value or any(ord(c) < 32 for c in value)):
        fail("Use absolute HOME and XDG roots outside Desktop profiles, without empty, . or .. components.")
    return Path(value)


profile = sys.argv[1]
app_id, log_name = (("ai.antiburn.desktop.debug", "antiburn-debug") if profile == "dev"
                    else ("ai.antiburn.desktop", "antiburn"))
os_name = platform.system()
home = root(os.environ.get("HOME", ""))
if os_name == "Darwin":
    library = home / "Library"
    dirs = [library / parent / app_id for parent in (
        "Application Support", "Caches", "Logs", "WebKit", "HTTPStorages")]
    dirs += [library / "Logs" / log_name, library / "Saved Application State" / (app_id + ".savedState")]
    legacy_cookie = library / "Cookies" / (app_id + ".binarycookies")
    files = [library / "Preferences" / (app_id + ".plist"),
             legacy_cookie,
             library / "HTTPStorages" / (app_id + ".binarycookies")]
elif os_name == "Linux":
    def xdg(name, default):
        return root(os.environ.get(name) or str(home / default))

    dirs = [xdg("XDG_DATA_HOME", ".local/share") / app_id,
            xdg("XDG_CONFIG_HOME", ".config") / app_id,
            xdg("XDG_CACHE_HOME", ".cache") / app_id,
            xdg("XDG_STATE_HOME", ".local/state") / log_name / "logs"]
    files = [dirs[1].parent / "autostart/antiburn.desktop"] if profile == "release" else []
else:
    fail("Desktop reset requires macOS or Linux.")

targets = dict.fromkeys(dirs + files)
dir_flags = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY
# Ancestors need search access only. macOS can deny read access to Library/Cookies.
ancestor_flags = os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_SEARCH", os.O_RDONLY)


def target_label(path):
    if os_name == "Darwin":
        return "~/" + str(path.relative_to(home))
    if path in files:
        return "autostart/antiburn.desktop under XDG_CONFIG_HOME"
    roots = ["XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME"]
    return f"{profile} storage under " + roots[dirs.index(path)]


def error_name(error):
    return errno.errorcode.get(error.errno, "unknown OS error")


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
    except OSError as error:
        fail(f"Could not {action} {target_label(path)} ({error_name(error)}). Check the path and its permissions.")
    except RecursionError:
        fail(f"Could not {action} {target_label(path)}. The directory tree is too deep.")


def run_tool(args, **options):
    try:
        return subprocess.run(args, **options)
    except OSError as error:
        fail(f"Could not start {args[0]} ({error_name(error)}). Check that it is installed and executable on PATH.")


def check_closed(args, label):
    result = run_tool(args, capture_output=True)
    # macOS lsof +D can print a matching PID and exit 1 when other files are closed.
    if result.returncode == 0 or result.stdout:
        fail("Close Antiburn and other Desktop storage readers before resetting.")
    if result.returncode != 1 or result.stderr:
        fail(f"Could not check {label} with {args[0]} (exit {result.returncode}). Check process and file access.")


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
    if os_name == "Linux":
        other_log_name = "antiburn" if profile == "dev" else "antiburn-debug"
        protected.extend((home / ".local/state" / other_log_name, dirs[3].parent.with_name(other_log_name)))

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
        if any(target == p or target in p.parents or p in target.parents for p in boundaries):
            fail(f"Cannot reset {target_label(path)}. It overlaps provider, shared, or other profile storage.")


def preflight():
    check_storage_boundaries()
    existing = []
    cookie_blocked = False
    for path in targets:
        present = check_target(path, remove=False)
        if present is None:
            cookie_blocked = True
        elif present:
            existing.append(path)
    for suffix in ("", "-wal", "-shm", "-journal"):
        db = dirs[0] / (log_name + ".sqlite3" + suffix)
        try:
            if not stat.S_ISREG(db.lstat().st_mode):
                fail("Unexpected Desktop database file type.")
        except FileNotFoundError:
            pass
        except OSError as error:
            fail(f"Could not inspect {db.name} ({error_name(error)}). Check database permissions.")
    check_closed(["pgrep", "-x", "antiburn"], "the Antiburn process")
    for path in existing:
        check_closed(["lsof", "-nP", "-Fp", "+D" if path in dirs else "--", str(path)], target_label(path))
    return existing, cookie_blocked


def clear_credentials():
    services = [app_id, app_id + ".typesafe"]
    if os_name == "Darwin":
        # The security CLI can report a failed keychain search as item-not-found.
        result = run_tool(["swift", "-", *services], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, input=b'''
import Foundation
import Security
var keychain: SecKeychain?
guard SecKeychainCopyDomainDefault(.user, &keychain) == errSecSuccess, let keychain else { exit(1) }
for service in CommandLine.arguments.dropFirst() {
    let query: [CFString: Any] = [kSecClass: kSecClassGenericPassword, kSecAttrService: service,
                                  kSecMatchSearchList: [keychain]]
    var status: OSStatus
    repeat { status = SecItemDelete(query as CFDictionary) } while status == errSecSuccess
    guard status == errSecItemNotFound else { exit(1) }
}
''')
        if result.returncode:
            fail("Could not clear Desktop credentials. Check Swift and Keychain access and retry.")
        return

    def empty(service):
        result = run_tool(["gdbus", "call", "--session", "--dest", "org.freedesktop.secrets",
                                 "--object-path", "/org/freedesktop/secrets", "--method",
                                 "org.freedesktop.Secret.Service.SearchItems", "{'service': '%s'}" % service],
                                capture_output=True)
        if result.returncode:
            fail("Could not check Desktop credentials. Check Secret Service access and retry.")
        return result.stdout.strip() == b"(@ao [], @ao [])"

    for service in services:
        if not empty(service):
            result = run_tool(["secret-tool", "clear", "service", service],
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            if result.returncode or not empty(service):
                fail("Could not clear Desktop credentials. Unlock the keyring and retry.")


try:
    if not home.is_dir() or home.resolve(strict=True) != home:
        fail("HOME must be an existing directory without symbolic links.")
except OSError as error:
    fail(f"Could not inspect HOME ({error_name(error)}). Check its path and permissions.")

preflight()
clear_credentials()
# Unlocking a keyring can wait for user input. Finish all checks before the first deletion.
existing, cookie_blocked = preflight()
for path in existing:
    if check_target(path, remove=True) is None:
        cookie_blocked = True
if os_name == "Darwin":
    result = run_tool(["swift", "-", app_id], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, input=b'''
import Foundation
UserDefaults.standard.removePersistentDomain(forName: CommandLine.arguments[1])
guard UserDefaults.standard.synchronize() else { exit(1) }
''')
    if result.returncode:
        fail("Could not clear Desktop preferences. Check Swift access and retry.")
if cookie_blocked:
    print(f"macOS denied access to {target_label(legacy_cookie)}. This legacy cookie may remain. "
          "Check that exact file from a terminal with access.", file=sys.stderr)
    print(f"Deleted the other {profile} Desktop data and credentials.")
else:
    print(f"Deleted the {profile} Desktop data and credentials.")
print(f"Start the {profile} app to run onboarding again.")
PY
