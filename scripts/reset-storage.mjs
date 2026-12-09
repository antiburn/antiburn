import { spawn } from "node:child_process";
import fs from "node:fs";
import { dirname, join } from "node:path";
import { setImmediate } from "node:timers/promises";
import { getSystemErrorName } from "node:util";

const { O_DIRECTORY, O_NOFOLLOW } = fs.constants;
// Linux O_PATH opens the entry itself, including symlinks, without reading it.
const O_PATH = 0o10000000;

function fdPath(fd) {
  return `/proc/self/fd/${fd}`;
}

function childPath(parent, name) {
  return Buffer.concat([Buffer.from(`${fdPath(parent)}/`), Buffer.from(name)]);
}

function entryLocation(fd) {
  return fs.readlinkSync(fdPath(fd), { encoding: "buffer" });
}

function entryMatches(path, entry) {
  const named = fs.lstatSync(path, { bigint: true, throwIfNoEntry: false });
  return named?.dev === entry.dev && named.ino === entry.ino;
}

function mountId(fd) {
  const info = fs.readFileSync(`/proc/self/fdinfo/${fd}`, "ascii");
  return /^mnt_id:[ \t]+([1-9]\d*)$/m.exec(info)?.[1];
}

/** Check whether an absolute path is at or below another path. */
export function contains(parent, child) {
  return (
    child === parent || child.startsWith(`${parent === "/" ? "" : parent}/`)
  );
}

/** Check containment in either direction. */
export function overlaps(left, right) {
  return contains(left, right) || contains(right, left);
}

function linuxMountTable() {
  const mounts = new Map();
  for (const line of fs
    .readFileSync("/proc/self/mountinfo", "latin1")
    .split("\n")) {
    const [id, , device, root, point] = line.split(" ");
    if (
      !/^[1-9]\d*$/.test(id) ||
      !/^\d+:\d+$/.test(device) ||
      !line.includes(" - ")
    )
      continue;
    if (mounts.has(id)) throw new Error("Duplicate mount ID.");
    mounts.set(id, { device, root, point });
  }
  return mounts;
}

function decodeMountPath(path) {
  if (!path?.startsWith("/") || /\\(?!040|011|012|134)/.test(path))
    throw new Error("Invalid mount path.");
  return path.replace(/\\(040|011|012|134)/g, (_, octal) =>
    String.fromCharCode(Number.parseInt(octal, 8)),
  );
}

/** Resolve a path within its filesystem. Skip covered mount rows. */
function mountedPath(path, mounts, expectedMountId) {
  // Linux paths can contain bytes that are not valid UTF-8.
  for (let ancestor = path; ; ancestor = dirname(ancestor)) {
    const name = Buffer.from(ancestor, "latin1");
    let fd;
    try {
      fd = fs.openSync(name, O_PATH | O_NOFOLLOW);
    } catch (error) {
      // A covered mount can have no entry or a file in its path.
      if (expectedMountId && ["ENOENT", "ENOTDIR"].includes(error.code)) return;
      // Missing reset and protected paths use the closest existing directory.
      if (error.code === "ENOENT" && ancestor !== "/") continue;
      throw error;
    }
    try {
      const id = mountId(fd);
      const mount = mounts.get(id);
      if (!mount) throw new Error("Missing mount information.");
      const point = decodeMountPath(mount.point);
      const root = decodeMountPath(mount.root);
      const location = entryLocation(fd).toString("latin1");
      const entry = fs.fstatSync(fd, { bigint: true });
      if (
        !contains(point, location) ||
        !entryMatches(name, entry) ||
        (ancestor !== path && !entry.isDirectory())
      )
        throw new Error("Path does not match its mount.");
      if (expectedMountId) {
        if (id !== expectedMountId) return;
        if (location !== path)
          throw new Error("Path does not match its mountpoint.");
      }
      const namespacePath = join(location, path.slice(ancestor.length));
      return {
        device: mount.device,
        path: join(root, namespacePath.slice(point.length)),
        namespacePath,
      };
    } finally {
      fs.closeSync(fd);
    }
  }
}

/** Find a Linux mount alias that overlaps a protected root or contains a visited path. */
export function findLinuxMountOverlap(targets, boundaries, visited) {
  try {
    const mounts = linuxMountTable();
    const project = (path) =>
      mountedPath(Buffer.from(path).toString("latin1"), mounts);
    const selected = targets.map((target) => ({
      target,
      ...project(target.path),
    }));
    const protectedPaths = Array.from(new Set(boundaries), project);
    const protectedComponents = visited.map(project);
    const protectedLocations = protectedPaths.map(
      (entry) => entry.namespacePath,
    );
    const devices = new Set(selected.map((entry) => entry.device));
    // A protected directory can contain a mount on one of the selected filesystems.
    for (const [id, mount] of mounts) {
      if (!devices.has(mount.device)) continue;
      const point = decodeMountPath(mount.point);
      if (!protectedLocations.some((location) => contains(location, point)))
        continue;
      const nested = mountedPath(point, mounts, id);
      if (nested) protectedPaths.push(nested);
    }
    return selected.find(
      ({ device, path }) =>
        protectedPaths.some(
          (entry) => entry.device === device && overlaps(path, entry.path),
        ) ||
        protectedComponents.some(
          (entry) => entry.device === device && contains(path, entry.path),
        ),
    )?.target;
  } catch {
    throw new Error(
      "Could not verify Linux mounts for Desktop and protected storage. Check /proc access and keep mounts in place during reset.",
    );
  }
}

export async function checkInterrupt(signal) {
  // Let Node deliver a pending SIGINT before the next file or credential change.
  await setImmediate();
  signal.throwIfAborted();
}

async function visitLinux(
  { path, location },
  fd,
  mount,
  kind,
  remove,
  signal,
  shallow = false,
) {
  if (remove) await checkInterrupt(signal);
  const entry = fs.fstatSync(fd, { bigint: true });
  if (kind && (kind === "directory" ? !entry.isDirectory() : !entry.isFile()))
    return "type";
  const current = mountId(fd);
  if (!current || !mount) return "mount-check";
  // A bind mount can have the same st_dev as its parent, including single files.
  if (current !== mount) return "mounted";
  if (shallow && !remove) return "present";
  // Compare the full location too. The parent descriptor can follow a move.
  if (
    remove &&
    (!entryLocation(fd).equals(location) || !entryMatches(path, entry))
  )
    return "changed";
  if (entry.isDirectory()) {
    for (const name of fs.readdirSync(fdPath(fd), {
      encoding: "buffer",
    })) {
      const child = childPath(fd, name);
      const childFd = fs.openSync(child, O_PATH | O_NOFOLLOW);
      try {
        const status = await visitLinux(
          {
            path: child,
            location: remove
              ? Buffer.concat([location, Buffer.from("/"), name])
              : null,
          },
          childFd,
          mount,
          null,
          remove,
          signal,
        );
        if (status !== "present") return status;
      } finally {
        fs.closeSync(childFd);
      }
    }
    if (remove) {
      await checkInterrupt(signal);
      if (!entryLocation(fd).equals(location) || !entryMatches(path, entry))
        return "changed";
      fs.rmdirSync(path);
    }
  } else if (remove) {
    fs.unlinkSync(path);
  }
  return "present";
}

async function walkLinux(target, remove, signal, shallow) {
  const parts = target.path.slice(1).split("/");
  const name = parts.pop();
  // Ancestors need search access. Only the selected tree needs to be listed.
  const flags = O_PATH | O_DIRECTORY | O_NOFOLLOW;
  let parent = fs.openSync("/", flags);
  try {
    let fd;
    let cookieLookup = false;
    try {
      for (const [index, part] of parts.entries()) {
        cookieLookup = target.kind === "cookie" && index === parts.length - 1;
        const next = fs.openSync(childPath(parent, part), flags);
        fs.closeSync(parent);
        parent = next;
      }
      cookieLookup = target.kind === "cookie";
      fd = fs.openSync(childPath(parent, name), O_PATH | O_NOFOLLOW);
    } catch (error) {
      if (error.code === "ENOENT") return "missing";
      if (cookieLookup && ["EACCES", "EPERM"].includes(error.code))
        return "protected";
      throw error;
    }
    try {
      const location = remove ? entryLocation(fd) : null;
      if (
        remove &&
        !entryMatches(target.path, fs.fstatSync(fd, { bigint: true }))
      )
        return "changed";
      // Keep the target and parent descriptors open while the walk yields.
      return await visitLinux(
        { path: childPath(parent, name), location },
        fd,
        mountId(parent),
        target.kind,
        remove,
        signal,
        shallow,
      );
    } finally {
      fs.closeSync(fd);
    }
  } finally {
    fs.closeSync(parent);
  }
}

function checkStatus(status, target, remove) {
  if (
    status === "present" ||
    status === "missing" ||
    (status === "protected" && target.kind === "cookie")
  )
    return status;
  const action = remove ? "remove" : "inspect";
  const prefix = `Could not ${action} ${target.label}.`;
  switch (status) {
    case "type":
      throw new Error(
        `${prefix} Unexpected Desktop storage file type or symbolic link.`,
      );
    case "mounted":
      throw new Error(
        `${prefix} Unmount volumes in or at Desktop storage before resetting.`,
      );
    case "mount-check":
      throw new Error(`${prefix} Could not check mounts in Desktop storage.`);
    case "changed":
      throw new Error(
        `${prefix} A Desktop storage entry moved or changed. Stop tools that can move this storage before retrying.`,
      );
    case "depth":
      throw new Error(`${prefix} The directory tree is too deep.`);
    default: {
      const code = /^errno ([1-9]\d{0,3})$/.exec(status ?? "")?.[1];
      if (!code)
        throw new Error(`${prefix} Check the path and its permissions.`);
      throw new Error(
        `Could not ${action} ${target.label} (${getSystemErrorName(-Number(code))}). Check the path and its permissions.`,
      );
    }
  }
}

/** Walk paths in order. A shallow check skips children. Removal always walks them. */
export async function walkTargets(
  targets,
  remove,
  signal,
  { shallow = false } = {},
) {
  if (targets.length === 0) return [];
  if (process.platform === "darwin") {
    signal.throwIfAborted();
    const source = fs.readFileSync(
      new URL("./reset-macos-storage.swift", import.meta.url),
      "utf8",
    );
    const child = spawn(
      "swift",
      [
        "-",
        "storage",
        ...targets.flatMap((target) => [target.kind, target.path]),
      ],
      {
        stdio: ["pipe", "pipe", "ignore"],
        signal,
        killSignal: "SIGINT",
      },
    );
    const output = await new Promise((done) => {
      let stdout = "";
      let failed = false;
      const markFailed = () => {
        failed = true;
      };
      child.on("error", markFailed);
      child.stdin.on("error", markFailed);
      child.stdout.setEncoding("utf8");
      child.stdout.on("error", markFailed);
      child.stdout.on("data", (chunk) => {
        if (failed) return;
        stdout += chunk;
        if (stdout.length > 1024 * 1024) {
          markFailed();
          child.kill("SIGINT");
        }
      });
      // An abort emits "error" before the helper has stopped.
      child.once("close", (status) =>
        done(failed || status !== 0 ? null : stdout),
      );
      child.stdin.end(
        `${source}\nwalkTargets(remove: ${remove}, shallow: ${shallow})\n`,
      );
    });
    await checkInterrupt(signal);
    if (output === null)
      throw new Error(
        "Could not check Desktop storage. Check Swift and file access.",
      );
    const replies = output.trimEnd().split("\n");
    return targets.map((target, index) =>
      checkStatus(replies[index], target, remove),
    );
  }
  const states = [];
  for (const target of targets) {
    let status;
    try {
      status = await walkLinux(target, remove, signal, shallow);
    } catch (error) {
      signal.throwIfAborted();
      status = error instanceof RangeError ? "depth" : `errno ${-error.errno}`;
    }
    states.push(checkStatus(status, target, remove));
  }
  return states;
}
