import OpenModelLink
import Security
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
                maxTotalMs: nil, onDelta: { _, _ in }, onWaiting: { _, _ in })
            XCTFail("a chat with an unknown host was sent")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "not_paired")
            XCTAssertTrue(error.needsPairingAgain)
        }
        do {
            _ = try await hosts.forget(hostId: String(repeating: "ab", count: 32))
            XCTFail("an unknown host was forgotten")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "not_paired")
        }
    }

    func testAStopByNameThatArrivesFirstStopsOnlyThatChat() async throws {
        let hosts = PairedHosts(directory: directory, keychainService: service)
        let host = String(repeating: "ab", count: 32)
        await hosts.stopChat(hostId: host, requestId: "one")
        // Nothing is looked up or sent for the stopped one, so it does not fail either.
        let stopped = try await hosts.chat(
            hostId: host, requestId: "one", bodyJson: "{}", maxWaitMs: nil, maxTotalMs: nil,
            onDelta: { _, _ in }, onWaiting: { _, _ in })
        XCTAssertFalse(stopped.complete)
        XCTAssertEqual(stopped.problem?.code, "cancelled")
        do {
            _ = try await hosts.chat(
                hostId: host, requestId: "two", bodyJson: "{}", maxWaitMs: nil, maxTotalMs: nil,
                onDelta: { _, _ in }, onWaiting: { _, _ in })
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
        // A host that has a key: the key must outlive the failed call.
        let paired = String(repeating: "ab", count: 32)
        let keys = KeyStore(service: service, account: paired)
        let key = generateKey()
        try keys.save(key)
        defer { try? keys.delete() }
        do {
            try await hosts.forget(hostId: paired)
            XCTFail("a host was forgotten from a list that cannot be read")
        } catch {
            XCTAssertEqual(HostError(error).code, "storage")
        }
        XCTAssertEqual(try keys.load(), key, "the key was deleted although the host is still listed")
        XCTAssertEqual(try Data(contentsOf: file), Data("not a list".utf8))
    }

    func testForgetAllMendsAListThatCannotBeRead() async throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let file = directory.appendingPathComponent("hosts.json")
        try Data("not a list".utf8).write(to: file)
        let one = KeyStore(service: service, account: String(repeating: "ab", count: 32))
        let two = KeyStore(service: service, account: String(repeating: "cd", count: 32))
        let other = KeyStore(service: service + ".other", account: String(repeating: "ab", count: 32))
        try one.save(generateKey())
        try two.save(generateKey())
        try other.save(generateKey())
        defer { try? other.delete() }
        let hosts = PairedHosts(directory: directory, keychainService: service)
        try await hosts.forgetAll()
        let list = try await hosts.list()
        XCTAssertEqual(list, [])
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        XCTAssertNil(try one.load())
        XCTAssertNil(try two.load())
        XCTAssertNotNil(try other.load(), "a key of another service was removed")
        // Nothing there: still no error.
        try await hosts.forgetAll()
    }

    func testASecondForgetAllWhileOneRunsIsRefused() async throws {
        guard let offerText = ProcessInfo.processInfo.environment["OML_OFFER_FORGET_ALL"] else {
            throw XCTSkip("No host: run this through run-in-simulator.py")
        }
        let hosts = PairedHosts(directory: directory, keychainService: service)
        let steps = Steps()
        await hosts.pair(offerText: offerText, manifestJson: exampleManifest) { step in
            if case let .checkPhrase(phrase) = step { print("OML-PHRASE OML_OFFER_FORGET_ALL \(phrase)") }
            steps.add(step)
        }
        guard case let .paired(host)? = steps.all.last else { return XCTFail("\(steps.all)") }
        // A chat keeps its connection, so the first forgetAll waits while closing it.
        let hello = try chatBody(capability: "chat", messages: [("user", "Say hello.")])
        let answer = try await hosts.chat(
            hostId: host.id, bodyJson: hello, maxWaitMs: nil, maxTotalMs: 60_000,
            onDelta: { _, _ in }, onWaiting: { _, _ in })
        XCTAssertTrue(answer.complete)

        func forgetAll() async -> String {
            do {
                try await hosts.forgetAll()
                return "done"
            } catch {
                return HostError(error).code
            }
        }
        async let first = forgetAll()
        async let second = forgetAll()
        let ends = await [first, second].sorted()
        XCTAssertEqual(ends, ["done", "invalid_input"])
        let list = try await hosts.list()
        XCTAssertEqual(list, [])
    }

    func testTheOldestStopThatArrivedFirstIsTheOneDropped() async throws {
        let hosts = PairedHosts(directory: directory, keychainService: service)
        let host = String(repeating: "ab", count: 32)
        for n in 0...32 { await hosts.stopChat(hostId: host, requestId: "r\(n)") }
        // 33 stops, room for 32: the first went, the last is kept.
        let newest = try await hosts.chat(
            hostId: host, requestId: "r32", bodyJson: "{}", maxWaitMs: nil, maxTotalMs: nil,
            onDelta: { _, _ in }, onWaiting: { _, _ in })
        XCTAssertEqual(newest.problem?.code, "cancelled")
        do {
            _ = try await hosts.chat(
                hostId: host, requestId: "r0", bodyJson: "{}", maxWaitMs: nil, maxTotalMs: nil,
                onDelta: { _, _ in }, onWaiting: { _, _ in })
            XCTFail("the oldest stop was kept")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "not_paired")
        }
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

    func testAKeychainFailureAfterApprovalStoresNothingAndEndsTheGrant() async throws {
        guard let offerText = ProcessInfo.processInfo.environment["OML_OFFER_KEY_FAILS"] else {
            throw XCTSkip("No host: run this through run-in-simulator.py")
        }
        // Something that is not a key sits where this host's key goes, so reading it fails.
        let hostId = try parseOffer(text: offerText).hostId
        let item: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: hostId,
            kSecAttrSynchronizable as String: false,
            kSecUseDataProtectionKeychain as String: true,
        ]
        SecItemDelete(item as CFDictionary)
        var bad = item
        bad[kSecValueData as String] = Data("not a key".utf8)
        XCTAssertEqual(SecItemAdd(bad as CFDictionary, nil), errSecSuccess)
        defer { SecItemDelete(item as CFDictionary) }

        let hosts = PairedHosts(directory: directory, keychainService: service)
        let steps = Steps()
        await hosts.pair(offerText: offerText, manifestJson: exampleManifest) { step in
            if case let .checkPhrase(phrase) = step { print("OML-PHRASE OML_OFFER_KEY_FAILS \(phrase)") }
            steps.add(step)
        }
        // The host approved; this device could not keep the key.
        guard case let .failed(error)? = steps.all.last else { return XCTFail("\(steps.all)") }
        XCTAssertEqual(error.code, "storage")
        XCTAssertFalse(FileManager.default.fileExists(atPath: directory.appendingPathComponent("hosts.json").path))
        // What was there is untouched. That the host no longer lists the app is checked by
        // the script, which asks the host.
        var found: CFTypeRef?
        var query = item
        query[kSecReturnData as String] = true
        XCTAssertEqual(SecItemCopyMatching(query as CFDictionary, &found), errSecSuccess)
        XCTAssertEqual(found as? Data, Data("not a key".utf8))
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
            onDelta: { _, soFar in grown.add(.checkPhrase(soFar)) }, onWaiting: { _, _ in })
        XCTAssertEqual(outcome.text, "Hello from the stub model.")
        XCTAssertTrue(outcome.complete)
        XCTAssertNil(outcome.problem)
        XCTAssertGreaterThan(grown.all.count, 1, "the answer arrived in one piece")
        XCTAssertEqual(grown.all.last, .checkPhrase("Hello from the stub model."))

        // A second message, with the connection of the first still kept.
        let second = try await again.chat(
            hostId: host.id, bodyJson: body, maxWaitMs: nil, maxTotalMs: 60_000,
            onDelta: { _, _ in }, onWaiting: { _, _ in })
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
                onDelta: { _, _ in }, onWaiting: { _, _ in })
            XCTFail("a chat with a forgotten host was sent")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "not_paired")
        }
    }
}

extension PairedHostsTests {
    /// A kept connection that the host's restart ended, and an answer cut off by the model.
    /// The request is sent again only when sending it failed; once the host has the request it
    /// is never sent twice, since the host may already be working on it.
    func testSendsAgainOnANewConnectionAfterTheHostRestartedAndKeepsAPartAnswer() async throws {
        guard let offerText = ProcessInfo.processInfo.environment["OML_OFFER_RECONNECT"] else {
            throw XCTSkip("No host: run this through run-in-simulator.py")
        }
        let hosts = PairedHosts(directory: directory, keychainService: service)
        let steps = Steps()
        await hosts.pair(offerText: offerText, manifestJson: exampleManifest) { step in
            if case let .checkPhrase(phrase) = step { print("OML-PHRASE OML_OFFER_RECONNECT \(phrase)") }
            steps.add(step)
        }
        guard case let .paired(host)? = steps.all.last else { return XCTFail("\(steps.all)") }
        let hello = try chatBody(capability: "chat", messages: [("user", "Say hello.")])
        let first = try await hosts.chat(
            hostId: host.id, bodyJson: hello, maxWaitMs: nil, maxTotalMs: 60_000,
            onDelta: { _, _ in }, onWaiting: { _, _ in })
        XCTAssertTrue(first.complete)

        // The script restarts the host on the same port. The connection kept from the first
        // chat is then over, and the next chat goes out once more on a new one.
        print("OML-RESTART OML_OFFER_RECONNECT")
        try await Task.sleep(nanoseconds: 6_000_000_000)
        let again = try await hosts.chat(
            hostId: host.id, bodyJson: hello, maxWaitMs: nil, maxTotalMs: 60_000,
            onDelta: { _, _ in }, onWaiting: { _, _ in })
        XCTAssertEqual(again.text, "Hello from the stub model.")
        XCTAssertTrue(again.complete)

        // The model stops after two words: what arrived is kept, and it says it ended early.
        let pieces = Steps()
        let cut = try await hosts.chat(
            hostId: host.id, bodyJson: try chatBody(capability: "chat", messages: [("user", "Cut off.")]),
            maxWaitMs: nil, maxTotalMs: 60_000,
            onDelta: { piece, _ in pieces.add(.checkPhrase(piece)) }, onWaiting: { _, _ in })
        XCTAssertEqual(cut.text, "Hello from")
        XCTAssertFalse(cut.complete)
        XCTAssertNotNil(cut.problem)
        XCTAssertEqual(pieces.all, [.checkPhrase("Hello"), .checkPhrase(" from")], "pieces, not the text so far")
        _ = try? await hosts.forget(hostId: host.id)
    }
}

extension PairedHostsTests {
    /// Forgetting a host that can't be reached: a chat that is still connecting comes back
    /// stopped, a chat or a second forget meanwhile is refused, and forgetting it again
    /// afterwards is `not_paired`.
    func testForgetStopsAChatThatIsConnectingAndForgettingTwiceIsNotPaired() async throws {
        guard let offerText = ProcessInfo.processInfo.environment["OML_OFFER_FORGET"] else {
            throw XCTSkip("No host: run this through run-in-simulator.py")
        }
        let hosts = PairedHosts(directory: directory, keychainService: service)
        let steps = Steps()
        await hosts.pair(offerText: offerText, manifestJson: exampleManifest) { step in
            if case let .checkPhrase(phrase) = step { print("OML-PHRASE OML_OFFER_FORGET \(phrase)") }
            steps.add(step)
        }
        guard case let .paired(host)? = steps.all.last else { return XCTFail("\(steps.all)") }
        let file = directory.appendingPathComponent("hosts.json")
        let hello = try chatBody(capability: "chat", messages: [("user", "Say hello.")])

        // A kept connection is not used for a host that is no longer in the list, as one a
        // chat kept while `forget` was removing the host.
        let first = try await hosts.chat(
            hostId: host.id, bodyJson: hello, maxWaitMs: nil, maxTotalMs: 60_000,
            onDelta: { _, _ in }, onWaiting: { _, _ in })
        XCTAssertTrue(first.complete)
        let saved = try Data(contentsOf: file)
        try Data("[]".utf8).write(to: file)
        do {
            _ = try await hosts.chat(
                hostId: host.id, bodyJson: hello, maxWaitMs: nil, maxTotalMs: 60_000,
                onDelta: { _, _ in }, onWaiting: { _, _ in })
            XCTFail("a kept connection was used for a host not in the list")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "not_paired")
        }
        try saved.write(to: file)

        // The host moves to an address where nothing answers, and the kept connection goes:
        // from now on each attempt to reach it waits out the connect time.
        await hosts.close()
        let moved = try String(contentsOf: file, encoding: .utf8)
            .replacingOccurrences(of: host.addresses[0], with: "127.0.0.1:9")
        try moved.write(to: file, atomically: true, encoding: .utf8)

        let connecting = Task {
            try await hosts.chat(
                hostId: host.id, bodyJson: hello, maxWaitMs: nil, maxTotalMs: 60_000,
                onDelta: { _, _ in }, onWaiting: { _, _ in })
        }
        try await Task.sleep(nanoseconds: 300_000_000)
        let forgetting = Task { try await hosts.forget(hostId: host.id) }
        try await Task.sleep(nanoseconds: 300_000_000)
        do {
            _ = try await hosts.forget(hostId: host.id)
            XCTFail("a second forget ran")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "invalid_input")
        }
        do {
            _ = try await hosts.chat(
                hostId: host.id, bodyJson: hello, maxWaitMs: nil, maxTotalMs: 60_000,
                onDelta: { _, _ in }, onWaiting: { _, _ in })
            XCTFail("a chat started while the host was being forgotten")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "not_paired")
        }

        let told = try await forgetting.value
        XCTAssertFalse(told, "nothing answers at the new address")
        let stopped = try await connecting.value
        XCTAssertFalse(stopped.complete)
        XCTAssertEqual(stopped.problem?.code, "cancelled", "stopped, not unreachable")
        let list = try await hosts.list()
        XCTAssertEqual(list, [])
        do {
            _ = try await hosts.chat(
                hostId: host.id, bodyJson: hello, maxWaitMs: nil, maxTotalMs: 60_000,
                onDelta: { _, _ in }, onWaiting: { _, _ in })
            XCTFail("a chat with a forgotten host was sent")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "not_paired")
        }
        do {
            _ = try await hosts.forget(hostId: host.id)
            XCTFail("a forgotten host was forgotten again")
        } catch let error as HostError {
            XCTAssertEqual(error.code, "not_paired")
        }
    }
}

extension PairedHostsTests {
    /// After the host's user revokes the app, the next chat says to pair again, and the
    /// host stays listed with that mark until the app forgets it.
    func testAHostThatRevokedTheAppIsListedAsNeedingANewPairing() async throws {
        guard let offerText = ProcessInfo.processInfo.environment["OML_OFFER_REVOKE"] else {
            throw XCTSkip("No host: run this through run-in-simulator.py")
        }
        let hosts = PairedHosts(directory: directory, keychainService: service)
        let steps = Steps()
        await hosts.pair(offerText: offerText, manifestJson: exampleManifest) { step in
            if case let .checkPhrase(phrase) = step { print("OML-PHRASE OML_OFFER_REVOKE \(phrase)") }
            steps.add(step)
        }
        guard case let .paired(host)? = steps.all.last else { return XCTFail("\(steps.all)") }
        XCTAssertFalse(host.needsPairingAgain)
        let hello = try chatBody(capability: "chat", messages: [("user", "Say hello.")])
        let first = try await hosts.chat(
            hostId: host.id, bodyJson: hello, maxWaitMs: nil, maxTotalMs: 60_000,
            onDelta: { _, _ in }, onWaiting: { _, _ in })
        XCTAssertTrue(first.complete)
        let before = try await hosts.list()
        XCTAssertEqual(before.map(\.needsPairingAgain), [false])

        // A chat that ends complete clears a mark.
        let file = directory.appendingPathComponent("hosts.json")
        let marked = try String(contentsOf: file, encoding: .utf8)
            .replacingOccurrences(of: #""needsPairingAgain":false"#, with: #""needsPairingAgain":true"#)
        try marked.write(to: file, atomically: true, encoding: .utf8)
        let markedNow = try await hosts.list()
        XCTAssertEqual(markedNow.map(\.needsPairingAgain), [true])
        let clearing = try await hosts.chat(
            hostId: host.id, bodyJson: hello, maxWaitMs: nil, maxTotalMs: 60_000,
            onDelta: { _, _ in }, onWaiting: { _, _ in })
        XCTAssertTrue(clearing.complete)
        let cleared = try await hosts.list()
        XCTAssertEqual(cleared.map(\.needsPairingAgain), [false])

        print("OML-REVOKE OML_OFFER_REVOKE")
        try await Task.sleep(nanoseconds: 2_000_000_000)
        do {
            _ = try await hosts.chat(
                hostId: host.id, bodyJson: hello, maxWaitMs: nil, maxTotalMs: 60_000,
                onDelta: { _, _ in }, onWaiting: { _, _ in })
            XCTFail("a revoked app was answered")
        } catch let error as HostError {
            XCTAssertTrue(error.needsPairingAgain, "\(error.code): \(error.message)")
        }
        let listed = try await hosts.list()
        XCTAssertEqual(listed.map(\.id), [host.id], "still listed until forgotten")
        XCTAssertEqual(listed.map(\.needsPairingAgain), [true])
        _ = try? await hosts.forget(hostId: host.id)
        let after = try await hosts.list()
        XCTAssertEqual(after, [])
    }

    /// A list saved before the mark existed reads as hosts with no mark.
    func testAListSavedBeforeTheMarkReadsWithoutIt() throws {
        let old = #"[{"id":"ab","name":"Desk","addresses":["127.0.0.1:1"],"pairedAt":1}]"#
        let host = try JSONDecoder().decode([PairedHost].self, from: Data(old.utf8))
        XCTAssertEqual(host, [PairedHost(id: "ab", name: "Desk", addresses: ["127.0.0.1:1"], pairedAt: 1, lastReachedAt: nil)])
        XCTAssertFalse(host[0].needsPairingAgain)
    }
}

/// Collects what a callback reports, from whatever thread it is called on.
private final class Steps: @unchecked Sendable {
    private let lock = NSLock()
    private var steps: [PairingStep] = []
    func add(_ step: PairingStep) { lock.withLock { steps.append(step) } }
    var all: [PairingStep] { lock.withLock { steps } }
}
