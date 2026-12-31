import OpenModelLink
import Security
import XCTest

/// The package's key store against a real Keychain: these tests run inside the example
/// app, in the Simulator or on a device, which have a Keychain of their own.
final class KeyStoreTests: XCTestCase {
    private static let service = "org.openmodellink.example.tests.\(UUID().uuidString)"
    private let store = KeyStore(service: KeyStoreTests.service, account: "host")

    override func tearDown() {
        try? store.delete()
    }

    func testAKeyOfTheWrongLengthIsNotStored() {
        XCTAssertThrowsError(try store.save(Data([1, 2, 3]))) { error in
            XCTAssertEqual(error as? KeyStoreError, .notAKey)
        }
    }

    func testThereIsNoKeyAtFirst() throws {
        XCTAssertNil(try store.load())
    }

    func testASavedKeyIsReadBackAndReplaced() throws {
        let (first, second) = (generateKey(), generateKey())
        try store.save(first)
        XCTAssertEqual(try store.load(), first)
        try store.save(second)
        XCTAssertEqual(try store.load(), second)
    }

    func testLoadOrCreateMakesOneKeyAndKeepsIt() throws {
        let key = try store.loadOrCreate()
        XCTAssertEqual(key.count, KeyStore.keyLength)
        XCTAssertEqual(try store.loadOrCreate(), key)
    }

    func testADeletedKeyIsGoneAndDeletingAgainIsFine() throws {
        try store.save(generateKey())
        try store.delete()
        XCTAssertNil(try store.load())
        try store.delete()
    }

    /// This device only, never synchronised, readable only while unlocked.
    func testTheItemStaysOnThisDevice() throws {
        try store.save(generateKey())
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: KeyStoreTests.service,
            kSecAttrSynchronizable as String: kSecAttrSynchronizableAny,
            kSecUseDataProtectionKeychain as String: true,
            kSecReturnAttributes as String: true,
        ]
        var found: CFTypeRef?
        XCTAssertEqual(SecItemCopyMatching(query as CFDictionary, &found), errSecSuccess)
        let attributes = try XCTUnwrap(found as? [String: Any])
        XCTAssertEqual(
            attributes[kSecAttrAccessible as String] as? String,
            kSecAttrAccessibleWhenUnlockedThisDeviceOnly as String)
        XCTAssertEqual(attributes[kSecAttrSynchronizable as String] as? Bool, false)
    }
}
