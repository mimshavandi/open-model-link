import OpenModelLink
import XCTest

@testable import OmlExample

/// Pairs with a reference host on this computer and streams one chat answer. The host, its
/// model and the person who approves are played by `run-in-simulator.py`, which gives the
/// offer in `OML_OFFER`. Without it there is no host to talk to, and the test is skipped.
final class PairAndChatTests: XCTestCase {
    func testPairsWithTheHostAndStreamsAnAnswer() async throws {
        guard let offerText = ProcessInfo.processInfo.environment["OML_OFFER"] else {
            throw XCTSkip("No host: run this through run-in-simulator.py")
        }
        let keys = KeyStore(
            service: "org.openmodellink.example.tests.\(UUID().uuidString)", account: "host")
        defer { try? keys.delete() }

        let offer = try parseOffer(text: offerText)
        let client = try await OmlClient.start(secretKey: try keys.loadOrCreate())
        let pairing = try await client.pair(offerText: offerText, manifestJson: exampleManifest)
        // The script compares this with the phrase the host shows, as a person would.
        print("OML-PHRASE OML_OFFER \(pairing.phrase())")
        guard case .approved = try await pairing.wait() else {
            return XCTFail("the host did not approve")
        }
        XCTAssertEqual(pairing.hostId(), offer.hostId)

        // A new connection with the saved id and addresses, as an app does on its next start.
        await client.close()
        let again = try await OmlClient.start(secretKey: try XCTUnwrap(try keys.load()))
        let link = try await again.connect(
            hostId: pairing.hostId(), addresses: pairing.addresses())
        let answer = try await link.chat(
            bodyJson: chatBody(capability: "chat", messages: [("user", "Say hello.")]),
            maxWaitMs: nil, maxTotalMs: 60_000)
        var pieces: [String] = []
        while let event = try await answer.next() {
            if case let .chunk(piece, _) = event, let piece { pieces.append(piece) }
        }
        XCTAssertEqual(pieces.joined(), "Hello from the stub model.")
        XCTAssertGreaterThan(pieces.count, 1, "the answer came in pieces")
        await again.close()
    }
}
