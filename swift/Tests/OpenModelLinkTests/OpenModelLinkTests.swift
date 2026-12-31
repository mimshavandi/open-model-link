import XCTest

@testable import OpenModelLink

final class InterfaceTests: XCTestCase {
    func testAKeyIs32BytesAndNotTheSameTwice() {
        let (a, b) = (generateKey(), generateKey())
        XCTAssertEqual(a.count, 32)
        XCTAssertNotEqual(a, b)
    }

    func testTextThatIsNoOfferIsRefused() {
        XCTAssertThrowsError(try parseOffer(text: "not an offer")) { error in
            XCTAssertTrue(error is OmlError, "\(error)")
        }
    }

    /// The library's own runtime runs under Swift's async calls: a client starts, says who
    /// it is, and closes.
    func testAClientStartsAndCloses() async throws {
        let client = try await OmlClient.start(secretKey: generateKey())
        XCTAssertFalse(client.appId().isEmpty)
        await client.close()
    }

    func testAKeyOfTheWrongLengthIsRefused() async {
        do {
            _ = try await OmlClient.start(secretKey: Data([1, 2, 3]))
            XCTFail("a three-byte key was taken")
        } catch {
            XCTAssertTrue(error is OmlError, "\(error)")
        }
    }
}

/// What can be checked without an app. Reading and writing the Keychain is tested in the
/// example app (Example/), because the Keychain refuses a test that has no app around it.
final class KeyStoreTests: XCTestCase {
    private let store = KeyStore(
        service: "org.openmodellink.tests.\(UUID().uuidString)", account: "host")

    func testAKeyOfTheWrongLengthIsNotStored() {
        XCTAssertThrowsError(try store.save(Data([1, 2, 3]))) { error in
            XCTAssertEqual(error as? KeyStoreError, .notAKey)
        }
    }

    /// A Mac test program has no data protection Keychain: the store must refuse, and not
    /// write to the login keychain instead.
    #if os(macOS)
        func testOnAMacWithoutTheEntitlementTheStoreRefuses() {
            XCTAssertThrowsError(try store.save(generateKey())) { error in
                guard case .keychain = error as? KeyStoreError else {
                    return XCTFail("\(error)")
                }
            }
        }
    #endif
}
