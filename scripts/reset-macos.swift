import Foundation
import Security

func report(_ message: String) {
  FileHandle.standardOutput.write(Data("\(message)\n".utf8))
}

// Send only fixed messages, selected service names, and numeric status codes.
func stop(_ message: String) -> Never {
  report("error \(message)")
  exit(1)
}

// Keep the same default user keychain through unlock and deletion.
var defaultKeychain: SecKeychain?
let defaultStatus = SecKeychainCopyDomainDefault(.user, &defaultKeychain)
guard defaultStatus == errSecSuccess, let keychain = defaultKeychain else {
  stop(
    "Could not open the default user keychain (OSStatus \(defaultStatus)). "
      + "Check the default keychain in Keychain Access and use the same macOS login as Desktop.")
}
var state: SecKeychainStatus = 0
let stateStatus = SecKeychainGetStatus(keychain, &state)
guard stateStatus == errSecSuccess else {
  stop(
    "Could not read the default user keychain status (OSStatus \(stateStatus)). "
      + "Check your login's keychain in Keychain Access.")
}
if state & SecKeychainStatus(kSecUnlockStateStatus) == 0 {
  let unlockStatus = SecKeychainUnlock(keychain, 0, nil, false)
  guard unlockStatus == errSecSuccess else {
    stop(
      "Could not unlock the default user keychain (OSStatus \(unlockStatus)). "
        + "Unlock it in Keychain Access and retry.")
  }
}
let interactionStatus = SecKeychainSetUserInteractionAllowed(false)
guard interactionStatus == errSecSuccess else {
  stop(
    "Could not prevent Keychain prompts during deletion (OSStatus \(interactionStatus)). "
      + "Run the reset from your macOS login session.")
}
report("ready")

// The reset script closes the pipe if its safety check fails.
guard readLine() == "clear credentials" else { exit(0) }
for service in CommandLine.arguments.dropFirst() {
  let query: [CFString: Any] = [
    kSecClass: kSecClassGenericPassword,
    kSecAttrService: service,
    kSecMatchSearchList: [keychain],
    kSecMatchLimit: kSecMatchLimitAll,
    kSecReturnRef: true,
  ]
  var matches: CFTypeRef?
  let status = SecItemCopyMatching(query as CFDictionary, &matches)
  if status == errSecItemNotFound { continue }
  guard status == errSecSuccess, let items = matches as? [SecKeychainItem] else {
    stop("Could not find credentials for \(service) (OSStatus \(status)).")
  }
  // Desktop created these items. Use item deletion, as the security command
  // does, instead of SecItemDelete's check for the creating app.
  for item in items {
    let status = SecKeychainItemDelete(item)
    guard status == errSecSuccess || status == errSecItemNotFound else {
      stop(
        "Could not clear credentials for \(service) (OSStatus \(status)). "
          + "Check that your default user keychain is unlocked and allows deletion in Keychain Access."
      )
    }
  }
}
report("credentials cleared")

guard readLine() == "clear preferences" else { exit(0) }
let appID = CommandLine.arguments[1]
let defaults = UserDefaults.standard
defaults.removePersistentDomain(forName: appID)
guard defaults.synchronize(), defaults.persistentDomain(forName: appID)?.isEmpty != false else {
  stop("Could not clear preferences for \(appID). Check access to ~/Library/Preferences and retry.")
}
report("preferences cleared")
