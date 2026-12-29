import Foundation
import Security

/// The paired Mac and its key. Stays on this iPhone: no backup, no iCloud.
enum Keychain {
    private static let item: [CFString: Any] = [
        kSecClass: kSecClassGenericPassword,
        kSecAttrService: "dev.agentdeck.phone",
        kSecAttrAccount: "mac",
    ]

    static func load() -> Pairing? {
        var found: CFTypeRef?
        let query = item.merging([kSecReturnData: true]) { a, _ in a }
        guard SecItemCopyMatching(query as CFDictionary, &found) == errSecSuccess, let data = found as? Data else { return nil }
        return try? JSONDecoder().decode(Pairing.self, from: data)
    }

    static func save(_ pairing: Pairing?) {
        SecItemDelete(item as CFDictionary)
        guard let pairing, let data = try? JSONEncoder().encode(pairing) else { return }
        let new = item.merging([
            kSecValueData: data,
            kSecAttrAccessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]) { a, _ in a }
        SecItemAdd(new as CFDictionary, nil)
    }
}
