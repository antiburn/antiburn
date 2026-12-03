import Foundation
import Security

func report(_ message: String) {
  FileHandle.standardOutput.write(Data("\(message)\n".utf8))
}

// Keep the same default user keychain through unlock and deletion.
var defaultKeychain: SecKeychain?
guard SecKeychainCopyDomainDefault(.user, &defaultKeychain) == errSecSuccess,
  let keychain = defaultKeychain
else { exit(1) }
var state: SecKeychainStatus = 0
guard SecKeychainGetStatus(keychain, &state) == errSecSuccess else { exit(1) }
if state & SecKeychainStatus(kSecUnlockStateStatus) == 0 {
  guard SecKeychainUnlock(keychain, 0, nil, false) == errSecSuccess else { exit(1) }
}
guard SecKeychainSetUserInteractionAllowed(false) == errSecSuccess else { exit(1) }
report("ready")

// The reset script closes the pipe if its safety check fails.
guard readLine() == "clear credentials" else { exit(0) }
for service in CommandLine.arguments.dropFirst() {
  let query: [CFString: Any] = [
    kSecClass: kSecClassGenericPassword,
    kSecAttrService: service,
    kSecMatchSearchList: [keychain],
  ]
  var status: OSStatus
  repeat { status = SecItemDelete(query as CFDictionary) } while status == errSecSuccess
  guard status == errSecItemNotFound else { exit(1) }
}
report("credentials cleared")

guard readLine() == "clear preferences" else { exit(0) }
UserDefaults.standard.removePersistentDomain(forName: CommandLine.arguments[1])
guard UserDefaults.standard.synchronize() else { exit(1) }
report("preferences cleared")
