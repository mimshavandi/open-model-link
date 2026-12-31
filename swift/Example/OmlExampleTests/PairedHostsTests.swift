import OpenModelLink
import XCTest

@testable import OmlExample

/// `PairedHosts`, the layer a bridge to another language sits on. It needs a Keychain, so
/// it is tested inside the app. The last test needs a host: `run-in-simulator.py` gives
/// the offer of a second one in `OML_OFFER_HOSTS`.
final class PairedHostsTests: XCTestCase {
    private var directory: URL!
    private var service: String!

    override func setUp() {
        let id = UUID().uuidString
        directory = FileManager.default.temporaryDirectory.appendingPathComponent("oml-\(id)")
        service = "org.openmodellink.example.tests.hosts.\(id)"
    }

    override func tearDown() {
        try? FileManager.default.removeItem(at: directory)
    }

    func testNoHostsAtFirstAndAnUnknownHostIsNotPaired() async throws {
        let hosts = PairedHosts(directory: directory, keychainService: service)
        let list = try await hosts.list()
        XCTAssertEqual(list, [])
        do {
            _ = try await hosts.chat(
                hostId: String(repeating: "ab", count: 32), bodyJson: "{}", maxWaitMs: nil,
                maxTotalMs: nil, onDelta: { _ in }, onWaiting: { _, _ in })
            XCTFail("a chat with an unknown host was sent")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "not_paired")
            XCTAssertTrue(error.needsPairingAgain)
        }
    }

    func testAStopByNameThatArrivesFirstStopsOnlyThatChat() async throws {
        let hosts = PairedHosts(directory: directory, keychainService: service)
        let host = String(repeating: "ab", count: 32)
        await hosts.stopChat(hostId: host, requestId: "one")
        // Nothing is looked up or sent for the stopped one, so it does not fail either.
        let stopped = try await hosts.chat(
            hostId: host, requestId: "one", bodyJson: "{}", maxWaitMs: nil, maxTotalMs: nil,
            onDelta: { _ in }, onWaiting: { _, _ in })
        XCTAssertFalse(stopped.complete)
        XCTAssertEqual(stopped.problem?.code, "cancelled")
        do {
            _ = try await hosts.chat(
                hostId: host, requestId: "two", bodyJson: "{}", maxWaitMs: nil, maxTotalMs: nil,
                onDelta: { _ in }, onWaiting: { _, _ in })
            XCTFail("the stop reached another chat")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "not_paired")
        }
    }

    func testAListThatCannotBeReadFailsAndIsLeftAsItIs() async throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let file = directory.appendingPathComponent("hosts.json")
        try Data("not a list".utf8).write(to: file)
        let hosts = PairedHosts(directory: directory, keychainService: service)
        do {
            _ = try await hosts.list()
            XCTFail("an unreadable list was read")
        } catch {
            XCTAssertEqual(HostError(error).code, "storage")
        }
        do {
            try await hosts.forget(hostId: String(repeating: "ab", count: 32))
            XCTFail("a host was forgotten from a list that cannot be read")
        } catch {
            XCTAssertEqual(HostError(error).code, "storage")
        }
        XCTAssertEqual(try Data(contentsOf: file), Data("not a list".utf8))
    }

    func testAHostWhoseKeyIsNotOnThisDeviceIsNotListed() async throws {
        // As after a restore on another device: the file came along, the key did not.
        let restored = PairedHost(
            id: String(repeating: "cd", count: 32), name: "Old", addresses: ["127.0.0.1:9"],
            pairedAt: 1, lastReachedAt: nil)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try JSONEncoder().encode([restored]).write(to: directory.appendingPathComponent("hosts.json"))
        let hosts = PairedHosts(directory: directory, keychainService: service)
        let list = try await hosts.list()
        XCTAssertEqual(list, [])
    }

    func testErrorsCrossAsCodesAndALostConnectionNeverMeansPairAgain() {
        let lost = HostError(OmlError.ConnectionLost)
        XCTAssertEqual(lost.code, "connection_lost")
        XCTAssertFalse(lost.needsPairingAgain)
        XCTAssertTrue(HostError(OmlError.ClosedByHost).needsPairingAgain)
        let revoked = HostError(
            OmlError.Host(
                kind: "grant_revoked", status: 403, message: "No longer paired.", param: nil,
                detailsJson: "{}"))
        XCTAssertEqual(revoked.code, "grant_revoked")
        XCTAssertEqual(revoked.status, 403)
        XCTAssertTrue(revoked.needsPairingAgain)
        XCTAssertEqual(HostError(OmlError.Unreachable(message: "x")).code, "unreachable")
        XCTAssertEqual(HostError(KeyStoreError.keychain(-25300)).code, "keychain")
    }

    func testABadOfferFailsPairingAndStoresNothing() async throws {
        let hosts = PairedHosts(directory: directory, keychainService: service)
        let steps = Steps()
        await hosts.pair(offerText: "not an offer", manifestJson: exampleManifest) { steps.add($0) }
        guard case let .failed(error)? = steps.all.last else { return XCTFail("\(steps.all)") }
        XCTAssertEqual(error.code, "offer_invalid")
        XCTAssertFalse(error.message.contains("OmlError"), "a Swift name as the message: \(error.message)")
        let list = try await hosts.list()
        XCTAssertEqual(list, [])
        XCTAssertFalse(FileManager.default.fileExists(atPath: directory.appendingPathComponent("hosts.json").path))
    }

    func testPairsListsChatsOnANewConnectionAndForgets() async throws {
        guard let offerText = ProcessInfo.processInfo.environment["OML_OFFER_HOSTS"] else {
            throw XCTSkip("No host: run this through run-in-simulator.py")
        }
        let hosts = PairedHosts(directory: directory, keychainService: service)
        let steps = Steps()
        await hosts.pair(offerText: offerText, manifestJson: exampleManifest) { step in
            // The script compares this with the phrase the host shows, as a person would.
            if case let .checkPhrase(phrase) = step { print("OML-PHRASE OML_OFFER_HOSTS \(phrase)") }
            steps.add(step)
        }
        guard case let .paired(host)? = steps.all.last else { return XCTFail("\(steps.all)") }
        XCTAssertEqual(host.id, try parseOffer(text: offerText).hostId)
        XCTAssertEqual(host.name, "Example host")
        let list = try await hosts.list()
        XCTAssertEqual(list.map(\.id), [host.id])
        // The key is in the Keychain under the host's id, and nowhere in the file.
        let key = try XCTUnwrap(try KeyStore(service: service, account: host.id).load())
        let file = try Data(contentsOf: directory.appendingPathComponent("hosts.json"))
        XCTAssertNil(file.range(of: key))
        XCTAssertFalse(String(decoding: file, as: UTF8.self).contains(key.base64EncodedString()))

        // As after the next start of the app: a new object, so a new connection.
        await hosts.close()
        let again = PairedHosts(directory: directory, keychainService: service)
        let grown = Steps()
        let body = try chatBody(capability: "chat", messages: [("user", "Say hello.")])
        let outcome = try await again.chat(
            hostId: host.id, bodyJson: body, maxWaitMs: nil, maxTotalMs: 60_000,
            onDelta: { grown.add(.checkPhrase($0)) }, onWaiting: { _, _ in })
        XCTAssertEqual(outcome.text, "Hello from the stub model.")
        XCTAssertTrue(outcome.complete)
        XCTAssertNil(outcome.problem)
        XCTAssertGreaterThan(grown.all.count, 1, "the answer arrived in one piece")
        XCTAssertEqual(grown.all.last, .checkPhrase("Hello from the stub model."))

        // A second message, with the connection of the first still kept.
        let second = try await again.chat(
            hostId: host.id, bodyJson: body, maxWaitMs: nil, maxTotalMs: 60_000,
            onDelta: { _ in }, onWaiting: { _, _ in })
        XCTAssertTrue(second.complete)

        // Forgetting tells the host, and removes the key and the entry.
        let told = try await again.forget(hostId: host.id)
        XCTAssertTrue(told, "the host did not confirm the end of the grant")
        let after = try await again.list()
        XCTAssertEqual(after, [])
        XCTAssertNil(try KeyStore(service: service, account: host.id).load())
        do {
            _ = try await again.chat(
                hostId: host.id, bodyJson: body, maxWaitMs: nil, maxTotalMs: 60_000,
                onDelta: { _ in }, onWaiting: { _, _ in })
            XCTFail("a chat with a forgotten host was sent")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "not_paired")
        }
    }
}

/// Collects what a callback reports, from whatever thread it is called on.
private final class Steps: @unchecked Sendable {
    private let lock = NSLock()
    private var steps: [PairingStep] = []
    func add(_ step: PairingStep) { lock.withLock { steps.append(step) } }
    var all: [PairingStep] { lock.withLock { steps } }
}
