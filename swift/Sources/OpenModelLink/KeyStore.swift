import Foundation
import Security

/// What went wrong with the Keychain.
public enum KeyStoreError: Error, Equatable {
    /// The Keychain refused, with its status code.
    case keychain(OSStatus)
    /// The stored item is not a key (not 32 bytes).
    case notAKey
}

/// Keeps the app's key in the Keychain, on this device only: the item is not synchronised
/// to other devices, is not in a backup that can be restored elsewhere, and can be read
/// only while the device is unlocked. One key pairs with one host, so use one `account`
/// for each host. `save` sets these rules; an item that something else stored under the
/// same names keeps its own rules until it is saved again.
///
/// It uses the data protection Keychain. On iOS every app has it. On macOS only an app
/// with a Keychain access group in its entitlements has it; without one every call throws
/// `KeyStoreError.keychain`, and nothing is written to the login keychain instead.
public struct KeyStore: Sendable {
    /// The length of a key in bytes.
    public static let keyLength = 32

    private let service: String
    private let account: String

    /// `service` names the app's use of the standard, for example its bundle id followed
    /// by ".oml"; `account` names the host the key is for.
    public init(service: String, account: String) {
        self.service = service
        self.account = account
    }

    private var item: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecAttrSynchronizable as String: false,
            kSecUseDataProtectionKeychain as String: true,
        ]
    }

    /// The stored key, or nil when there is none.
    public func load() throws -> Data? {
        var query = item
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var found: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &found)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess else { throw KeyStoreError.keychain(status) }
        guard let key = found as? Data, key.count == Self.keyLength else {
            throw KeyStoreError.notAKey
        }
        return key
    }

    /// Stores `key`, in place of the one that was there.
    public func save(_ key: Data) throws {
        guard key.count == Self.keyLength else { throw KeyStoreError.notAKey }
        let values: [String: Any] = [
            kSecValueData as String: key,
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]
        var status = SecItemUpdate(item as CFDictionary, values as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(item.merging(values) { _, new in new } as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw KeyStoreError.keychain(status) }
    }

    /// Removes every key stored under `service`, whatever host it was for. Removing none is
    /// not an error. No access group is named, so this removes them in every keychain access
    /// group the app can reach, including ones it shares with its extensions.
    public static func deleteAll(service: String) throws {
        let all: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrSynchronizable as String: false,
            kSecUseDataProtectionKeychain as String: true,
        ]
        let status = SecItemDelete(all as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw KeyStoreError.keychain(status)
        }
    }

    /// Removes the key. Removing one that isn't there is not an error.
    public func delete() throws {
        let status = SecItemDelete(item as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw KeyStoreError.keychain(status)
        }
    }

    /// The stored key, or a new one that is stored before it is returned. Two callers at
    /// the same moment get the same key: the one whose key was not stored reads the other's.
    public func loadOrCreate() throws -> Data {
        if let key = try load() { return key }
        let key = generateKey()
        var new = item
        new[kSecValueData as String] = key
        new[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let status = SecItemAdd(new as CFDictionary, nil)
        if status == errSecDuplicateItem, let other = try load() { return other }
        guard status == errSecSuccess else { throw KeyStoreError.keychain(status) }
        return key
    }
}
