import Darwin
import Foundation

// The reset tests run without a controlling terminal. Give Bash one so the
// tests use the same confirmation path as an interactive reset.
guard CommandLine.arguments.count >= 3 else { exit(2) }
let answer = Array((CommandLine.arguments[1] + "\n").utf8)
let arguments = ["/bin/bash"] + Array(CommandLine.arguments.dropFirst(2))
var command: [UnsafeMutablePointer<CChar>?] = arguments.map { word in
  word.withCString { strdup($0) }
}
command.append(nil)
var master: Int32 = -1
let child = forkpty(&master, nil, nil, nil)
guard child >= 0 else { exit(2) }
if child == 0 {
  execv(command[0]!, &command)
  _exit(127)
}
if answer.withUnsafeBytes({ write(master, $0.baseAddress, $0.count) }) != answer.count {
  close(master)
  exit(2)
}
var buffer = [UInt8](repeating: 0, count: 4096)
while true {
  let count = read(master, &buffer, buffer.count)
  if count < 0 && errno == EINTR { continue }
  if count <= 0 { break }
  FileHandle.standardOutput.write(Data(buffer.prefix(count)))
}
close(master)
var status: Int32 = 0
while waitpid(child, &status, 0) < 0 {
  if errno != EINTR { exit(2) }
}
exit(status & 0x7f == 0 ? (status >> 8) & 0xff : 1)
