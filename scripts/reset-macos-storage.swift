import Darwin

private struct StorageFailure: Error {
  let status: String

  init(_ status: String) {
    self.status = status
  }
}

private func checkMount(_ fd: Int32) throws {
  var attributes = attrlist()
  attributes.bitmapcount = UInt16(ATTR_BIT_MAP_COUNT)
  attributes.dirattr = attrgroup_t(ATTR_DIR_MOUNTSTATUS)
  var reply = (length: UInt32(0), flags: UInt32(0))
  let size = MemoryLayout.size(ofValue: reply)
  guard fgetattrlist(fd, &attributes, &reply, size, 0) == 0, reply.length == size else {
    throw StorageFailure("mount-check")
  }
  guard reply.flags == 0 else { throw StorageFailure("mounted") }
}

private func pathBytes(_ path: UnsafePointer<CChar>) -> [CChar] {
  Array(UnsafeBufferPointer(start: path, count: strlen(path) + 1))
}

private func resolvedLocation(_ path: String) -> [CChar]? {
  guard let resolved = realpath(path, nil) else { return nil }
  defer { free(resolved) }
  return pathBytes(resolved)
}

// Removal uses the expected path bytes, including the terminating NUL.
// Inspection passes no location.
private func walkDirectory(
  _ parent: Int32, _ name: UnsafePointer<CChar>, location: [CChar]?, depth: Int
) throws {
  guard depth < 1000 else { throw StorageFailure("depth") }
  let fd = openat(parent, name, O_DIRECTORY | O_NOFOLLOW | O_RDONLY)
  guard fd >= 0 else { throw StorageFailure("errno \(errno)") }
  guard let stream = fdopendir(fd) else {
    let error = errno
    close(fd)
    throw StorageFailure("errno \(error)")
  }
  defer { closedir(stream) }
  try checkMount(fd)

  func checkLocation(_ expected: [CChar]) throws {
    var actual = [CChar](repeating: 0, count: Int(MAXPATHLEN))
    let result = actual.withUnsafeMutableBufferPointer {
      fcntl(fd, F_GETPATH, $0.baseAddress!)
    }
    var opened = stat()
    var named = stat()
    guard result == 0, actual.starts(with: expected),
      fstat(fd, &opened) == 0,
      fstatat(parent, name, &named, AT_SYMLINK_NOFOLLOW) == 0,
      opened.st_dev == named.st_dev, opened.st_ino == named.st_ino
    else { throw StorageFailure("changed") }
  }

  func visit(_ child: UnsafePointer<CChar>) throws {
    var info = stat()
    guard fstatat(fd, child, &info, AT_SYMLINK_NOFOLLOW) == 0 else {
      throw StorageFailure("errno \(errno)")
    }
    if info.st_mode & S_IFMT == S_IFDIR {
      let childLocation = location.map { Array($0.dropLast()) + [0x2f] + pathBytes(child) }
      try walkDirectory(fd, child, location: childLocation, depth: depth + 1)
    } else if let location {
      try checkLocation(location)
      guard unlinkat(fd, child, 0) == 0 else { throw StorageFailure("errno \(errno)") }
    }
  }

  // Removing an entry can change the order of the remaining entries.
  var names: [[CChar]] = []
  while true {
    errno = 0
    guard let entry = readdir(stream) else {
      if errno != 0 { throw StorageFailure("errno \(errno)") }
      break
    }
    try withUnsafePointer(to: &entry.pointee.d_name) { bytes in
      let child = UnsafeRawPointer(bytes).assumingMemoryBound(to: CChar.self)
      if strcmp(child, ".") == 0 || strcmp(child, "..") == 0 { return }
      if location != nil {
        names.append(pathBytes(child))
      } else {
        try visit(child)
      }
    }
  }
  for name in names {
    try name.withUnsafeBufferPointer { try visit($0.baseAddress!) }
  }
  if let location {
    try checkLocation(location)
    guard unlinkat(parent, name, AT_REMOVEDIR) == 0 else { throw StorageFailure("errno \(errno)") }
  }
}

private func lookupFailure(_ error: Int32, cookie: Bool) throws -> String {
  if error == ENOENT { return "missing" }
  if cookie && (error == EACCES || error == EPERM) { return "protected" }
  throw StorageFailure("errno \(error)")
}

private func walkTarget(_ path: String, kind: String, remove: Bool, shallow: Bool) throws -> String {
  let parts = path.utf8.split(separator: 0x2f).map { String(decoding: $0, as: UTF8.self) }
  guard let name = parts.last else { throw StorageFailure("type") }
  // Save the canonical spelling before opening directories that can move.
  let location = remove && kind == "directory" ? resolvedLocation(path) : nil
  // Cookies can allow searching for one name even when listing fails.
  let flags = O_DIRECTORY | O_NOFOLLOW | O_SEARCH
  var parent = open("/", flags)
  guard parent >= 0 else { throw StorageFailure("errno \(errno)") }
  defer { close(parent) }
  for (index, part) in parts.dropLast().enumerated() {
    let next = openat(parent, part, flags)
    guard next >= 0 else {
      return try lookupFailure(errno, cookie: kind == "cookie" && index == parts.count - 2)
    }
    close(parent)
    parent = next
  }
  var info = stat()
  guard fstatat(parent, name, &info, AT_SYMLINK_NOFOLLOW) == 0 else {
    return try lookupFailure(errno, cookie: kind == "cookie")
  }
  let expected = kind == "directory" ? S_IFDIR : S_IFREG
  guard info.st_mode & S_IFMT == expected else { throw StorageFailure("type") }
  if shallow && !remove { return "present" }
  if kind == "directory" {
    if remove && location == nil { throw StorageFailure("changed") }
    try name.withCString { try walkDirectory(parent, $0, location: location, depth: 0) }
  } else if remove && unlinkat(parent, name, 0) != 0 {
    throw StorageFailure("errno \(errno)")
  }
  return "present"
}

// The confirmed reset supplies selected types and paths. Return only safe
// status strings and stop at the first failed lookup or removal.
func walkTargets(remove: Bool, shallow: Bool = false) {
  var args = CommandLine.arguments.dropFirst(2).makeIterator()
  do {
    while let kind = args.next(), let path = args.next() {
      print(try walkTarget(path, kind: kind, remove: remove, shallow: shallow))
    }
  } catch let error as StorageFailure {
    print(error.status)
  } catch {
    print("failed")
  }
}
