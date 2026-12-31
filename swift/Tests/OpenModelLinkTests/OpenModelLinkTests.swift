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
