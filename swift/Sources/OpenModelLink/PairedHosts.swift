import Foundation

/// A host this app is paired with, as it is kept on the device.
public struct PairedHost: Codable, Sendable, Equatable {
    public var id: String
    /// The name from the pairing offer. The host chose it and nothing verified it.
    public var name: String?
    public var addresses: [String]
    /// Unix time in seconds.
    public var pairedAt: UInt64
    public var lastReachedAt: UInt64?
    /// True once a call to this host ended in an error that says to pair again (the host
    /// revoked the app, or refused a new connection). The device learns of a revoke only on
    /// its next contact, so the mark comes from that call. Pairing again with the host, or a
    /// chat that ends complete, clears it. The host stays listed until the app forgets it.
    public var needsPairingAgain: Bool

    public init(
        id: String, name: String?, addresses: [String], pairedAt: UInt64, lastReachedAt: UInt64?,
        needsPairingAgain: Bool = false
    ) {
        (self.id, self.name, self.addresses) = (id, name, addresses)
        (self.pairedAt, self.lastReachedAt) = (pairedAt, lastReachedAt)
        self.needsPairingAgain = needsPairingAgain
    }

    // A list saved before the mark existed has no such field: no mark.
    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        id = try values.decode(String.self, forKey: .id)
        name = try values.decodeIfPresent(String.self, forKey: .name)
        addresses = try values.decode([String].self, forKey: .addresses)
        pairedAt = try values.decode(UInt64.self, forKey: .pairedAt)
        lastReachedAt = try values.decodeIfPresent(UInt64.self, forKey: .lastReachedAt)
        needsPairingAgain = try values.decodeIfPresent(Bool.self, forKey: .needsPairingAgain) ?? false
    }
}

/// An error in values that cross a bridge to another language: a code, a sentence, and
/// whether the app has to pair again.
public struct HostError: Error, Sendable, Equatable {
    /// The host's error type (`grant_revoked`, `queue_full`, …) or one of the client's own:
    /// `offer_invalid`, `offer_expired`, `relay_not_supported`, `unreachable`,
    /// `connection_lost`, `closed_by_host`, `cut_off`, `timeout`, `cancelled`,
    /// `invalid_input`, `protocol`, `not_paired`, `refused`, `keychain`, `storage`.
    public var code: String
    /// The library's sentence, or the host's, cleaned and cut by the library.
    public var message: String
    public var needsPairingAgain: Bool
    public var status: UInt16?
    public var param: String?
    /// The host's `oml` details as JSON, as the host sent them: text from outside.
    public var detailsJson: String?

    public init(code: String, message: String, needsPairingAgain: Bool = false) {
        self.code = code
        self.message = message
        self.needsPairingAgain = needsPairingAgain
    }

    public init(_ error: Error) {
        if let already = error as? HostError {
            self = already
            return
        }
        guard let error = error as? OmlError else {
            if case let KeyStoreError.keychain(status) = error {
                self.init(code: "keychain", message: "The Keychain answered \(status).")
            } else {
                self.init(code: "storage", message: "Something on this device could not be read or written.")
            }
            return
        }
        let again = pairAgain(error)
        // The generated description is the case's Swift name: not a sentence to show.
        switch error {
        case let .Host(kind, status, message, param, detailsJson):
            self.init(code: kind, message: message, needsPairingAgain: again)
            (self.status, self.param, self.detailsJson) = (status, param, detailsJson)
        case let .OfferInvalid(message): self.init(code: "offer_invalid", message: message)
        case .OfferExpired: self.init(code: "offer_expired", message: "The pairing offer has expired.")
        case .RelayNotSupported:
            self.init(code: "relay_not_supported", message: "The offer needs a relay, which is not supported.")
        case let .Unreachable(message): self.init(code: "unreachable", message: message)
        case .ClosedByHost:
            self.init(
                code: "closed_by_host", message: "The host closed the connection without an answer.",
                needsPairingAgain: again)
        case .ConnectionLost: self.init(code: "connection_lost", message: "The connection to the host was lost.")
        case .CutOff: self.init(code: "cut_off", message: "The answer was cut off.")
        case .TimedOut: self.init(code: "timeout", message: "The host sent nothing for too long.")
        case .Cancelled: self.init(code: "cancelled", message: "Stopped.")
        case let .InvalidInput(message): self.init(code: "invalid_input", message: message)
        case let .Protocol(message): self.init(code: "protocol", message: message)
        }
    }
}

/// The library's rule, under a name that the property above does not hide. The file is also
/// compiled outside this package, so the function is not named through the module.
private func pairAgain(_ error: OmlError) -> Bool { needsPairingAgain(error: error) }

/// What happens while pairing, in order: the phrase to show, then the end.
public enum PairingStep: Sendable, Equatable {
    /// Show this phrase until the next step, so the person can compare it with the host's.
    case checkPhrase(String)
    case paired(PairedHost)
    /// Includes `refused`, `offer_expired` and `cancelled`.
    case failed(HostError)
}

/// The end of a chat request.
public struct ChatOutcome: Sendable, Equatable {
    /// The whole answer, or what arrived of it.
    public var text: String
    /// False when the answer ended early: stopped, cut off, or too slow. `problem` says why.
    public var complete: Bool
    public var problem: HostError?
    /// The `model` the host named in the answer, if it named one.
    public var model: String?
    /// The answer's `usage` object as JSON, if the host sent one.
    public var usageJson: String?
    public var timings: Timings
}

/// Several paired hosts for one app: a key for each in the Keychain, their ids and addresses
/// in a file, and pairing and chat by host id. It is the layer a bridge to another language
/// sits on: nothing it returns or takes is a key, and a caller never holds a connection.
///
/// A connection is kept between requests. When a kept one turns out to be over, because the
/// app was in the background or the host was restarted, the request is sent once more on a
/// new connection; only what a new connection says decides whether the app is still paired.
public actor PairedHosts {
    /// The pairing that is running. Its fields are read and written on the actor only.
    private final class PairingRun {
        var client: OmlClient?
        var request: Pairing?
        var cancelled = false
        /// The host has approved and the key is being stored: too late to cancel.
        var storing = false
    }

    private let file: URL
    private let keychainService: String
    private var open: [String: (client: OmlClient, link: HostLink)] = [:]
    /// The chat that is running with each host, by the caller's name for it.
    private var busy: [String: String] = [:]
    private var answers: [String: ChatAnswer] = [:]
    private var stopped: Set<String> = []
    /// Hosts that `forget` is removing: no chat starts with them meanwhile.
    private var forgetting: Set<String> = []
    /// While `forgetAll` runs: chats are refused, as with `forget` for one host.
    private var forgettingAll = false
    /// Chats stopped by name before they began here: a stop can overtake its chat. The
    /// oldest goes first when there are too many, so a recent stop is never lost.
    private var stoppedEarlier: [String] = []
    private static let stoppedEarlierLimit = 32
    private var pairing: PairingRun?

    /// `directory` holds `hosts.json`; it is made if it is not there. `keychainService`
    /// names this app's keys in the Keychain, one item per host.
    public init(directory: URL, keychainService: String) {
        file = directory.appendingPathComponent("hosts.json")
        self.keychainService = keychainService
    }

    private func keys(for hostId: String) -> KeyStore {
        KeyStore(service: keychainService, account: hostId)
    }

    // MARK: The list

    /// The hosts this app is paired with. A host whose key is not on this device, as after
    /// a restore on another device, is not in the list. A list that cannot be read is an
    /// error (`storage`), here and in every other call: nothing is guessed or thrown away.
    public func list() throws -> [PairedHost] {
        try saved().filter { (try keys(for: $0.id).load()) != nil }
    }

    private func saved() throws -> [PairedHost] {
        guard FileManager.default.fileExists(atPath: file.path) else { return [] }
        return try JSONDecoder().decode([PairedHost].self, from: Data(contentsOf: file))
    }

    private func save(_ hosts: [PairedHost]) throws {
        var directory = file.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        // The key never leaves the device, so the list has no use in a backup either. Set
        // on the folder, it holds for the file however often the file is replaced.
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try directory.setResourceValues(values)
        var options: Data.WritingOptions = [.atomic]
        #if os(iOS)
            options.insert(.completeFileProtection)
        #endif
        try JSONEncoder().encode(hosts).write(to: file, options: options)
    }

    // MARK: Pairing

    /// Pairs with the host of `offerText`. Call it after the person has confirmed the
    /// host's name from `parseOffer`. Reports the phrase, then how it ended, and returns
    /// then. One pairing runs at a time. Pairing again with a host replaces its key here;
    /// the host keeps the grant of the old key until its user revokes it there.
    public func pair(
        offerText: String, manifestJson: String, onStep: @Sendable (PairingStep) -> Void
    ) async {
        guard pairing == nil else {
            return onStep(.failed(HostError(code: "invalid_input", message: "A pairing is already running.")))
        }
        let run = PairingRun()
        pairing = run
        defer { if pairing === run { pairing = nil } }
        do {
            let offer = try parseOffer(text: offerText)
            // A list that cannot be read fails here, before the host is asked anything.
            _ = try saved()
            // A new key for each pairing. It is stored only when the host has approved.
            let key = generateKey()
            let client = try await OmlClient.start(secretKey: key)
            run.client = client
            do {
                if run.cancelled { throw OmlError.Cancelled }
                let request = try await client.pair(offerText: offerText, manifestJson: manifestJson)
                run.request = request
                if run.cancelled {
                    try? await request.abandon()
                    throw OmlError.Cancelled
                }
                onStep(.checkPhrase(request.phrase()))
                switch try await request.wait() {
                case .approved:
                    if run.cancelled {
                        // Given up here while the host approved: the grant is not wanted.
                        await end(grantOn: request.link())
                        throw OmlError.Cancelled
                    }
                    run.storing = true
                    let now = UInt64(Date().timeIntervalSince1970)
                    let host = PairedHost(
                        id: request.hostId(), name: offer.hostName, addresses: request.addresses(),
                        pairedAt: now, lastReachedAt: now)
                    let keys = keys(for: host.id)
                    await drop(host.id)
                    // Whatever fails from here on, the host is told: it has a grant for a
                    // key that this device did not keep.
                    var before: Data?
                    var replaced = false
                    do {
                        before = try keys.load()
                        try keys.save(key)
                        replaced = true
                        try save(try saved().filter { $0.id != host.id } + [host])
                    } catch {
                        // Not stored: the device is as it was.
                        if replaced {
                            if let before { try? keys.save(before) } else { try? keys.delete() }
                        }
                        await end(grantOn: request.link())
                        throw error
                    }
                    open[host.id] = (client, request.link())
                    onStep(.paired(host))
                    return
                case .refused:
                    throw HostError(code: "refused", message: "The host's user did not approve.")
                case .expired:
                    throw HostError(code: "timeout", message: "Nobody answered on the host in time.")
                }
            } catch {
                await client.close()
                throw error
            }
        } catch {
            // Closing the client under a waiting request ends it with another error.
            onStep(.failed(HostError(run.cancelled ? OmlError.Cancelled : error)))
        }
    }

    private func end(grantOn link: HostLink) async {
        _ = try? await link.call(method: "DELETE", path: "/oml/v0/grant", bodyJson: nil)
    }

    /// Gives up the pairing that is running. `pair` then ends with `cancelled`, unless the
    /// host had approved and the key was already being stored. The host is told when it
    /// has a request from this app by then.
    public func cancelPairing() async {
        guard let run = pairing, !run.storing, !run.cancelled else { return }
        run.cancelled = true
        try? await run.request?.abandon()
        await run.client?.close()
    }

    // MARK: Forgetting

    /// Removes the host and its key from this device. First asks the host to end the grant,
    /// which needs the host to be reachable: before the host is removed that takes up to the
    /// connect wait (10 seconds) with the host off or on another network, and up to the
    /// response wait (30 seconds) with a host that is reached but doesn't answer. So show
    /// that something is happening. True when the host confirmed; with false, the host still
    /// lists the app until its user revokes it there.
    ///
    /// A chat with the host that is running, or still connecting, is stopped and returns
    /// as stopped; a chat that would start meanwhile is refused (`not_paired`). A host that
    /// is not in the list is `not_paired`, also when it was just forgotten; a second
    /// `forget` while one runs is `invalid_input`.
    @discardableResult
    public func forget(hostId: String) async throws -> Bool {
        // A list that cannot be read fails here, with the key and the grant untouched.
        guard try saved().contains(where: { $0.id == hostId }) else { throw Self.notPaired }
        guard !forgetting.contains(hostId) else {
            throw HostError(code: "invalid_input", message: "This host is already being forgotten.")
        }
        forgetting.insert(hostId)
        defer { forgetting.remove(hostId) }
        stopChat(hostId: hostId)
        var told = false
        var mayConnectAgain = open[hostId] != nil
        while true {
            do {
                let reply = try await link(to: hostId).call(
                    method: "DELETE", path: "/oml/v0/grant", bodyJson: nil)
                told = (200..<300).contains(reply.status)
            } catch OmlError.ConnectionLost where mayConnectAgain, OmlError.ClosedByHost where mayConnectAgain {
                // The kept connection was over: ask once more on a new one.
                mayConnectAgain = false
                await drop(hostId)
                continue
            } catch {}
            break
        }
        await drop(hostId)
        try keys(for: hostId).delete()
        try save(try saved().filter { $0.id != hostId })
        // A chat that finished connecting while the first drop waited kept its connection;
        // with the key gone, nothing connects any more.
        await drop(hostId)
        return told
    }

    /// Removes the list of hosts and every key of this app's `keychainService`, for a list
    /// that cannot be read (`storage`), which nothing else can mend. Call it only after the
    /// person agreed: no host is told, so each still lists the app until its user revokes it
    /// there. Afterwards the app has no hosts and can pair again. Refused while a pairing
    /// runs, which could store a key meanwhile; running chats are stopped, and a chat
    /// started while this runs is `not_paired`. A second call while one runs is
    /// `invalid_input`.
    public func forgetAll() async throws {
        guard pairing == nil else {
            throw HostError(code: "invalid_input", message: "A pairing is running.")
        }
        guard !forgettingAll else {
            throw HostError(code: "invalid_input", message: "Forgetting every host is already running.")
        }
        forgettingAll = true
        defer { forgettingAll = false }
        // Running chats, and chats still connecting, come back stopped.
        for hostId in Array(busy.keys) { stopChat(hostId: hostId) }
        for hostId in Array(open.keys) { await drop(hostId) }
        var failure: Error?
        do {
            // A pairing may have begun while this waited for the connections to close.
            guard pairing == nil else {
                throw HostError(code: "invalid_input", message: "A pairing is running.")
            }
            try KeyStore.deleteAll(service: keychainService)
            if FileManager.default.fileExists(atPath: file.path) { try FileManager.default.removeItem(at: file) }
        } catch {
            failure = error
        }
        // Connections a chat kept while the drops above waited, dropped however this ends.
        // With the keys gone, nothing connects any more. If deleting failed, a chat that
        // began earlier may still keep a connection made during this drop; `link(to:)`
        // uses it only for a host still in the list, with its key still there.
        for hostId in Array(open.keys) { await drop(hostId) }
        if let failure { throw failure }
    }

    // MARK: Chat

    /// Sends a chat request and reports the answer as it grows: `onDelta` gets each new
    /// piece and the whole text so far, so a bridge can send only the piece. `bodyJson` is
    /// the request without `stream`. One chat per host at a time; `requestId` is the caller's name for
    /// this one. Throws when nothing was answered. When part of an answer arrived, or the
    /// chat was stopped, returns what there is with `complete` false.
    public func chat(
        hostId: String, requestId: String = "", bodyJson: String, maxWaitMs: UInt64?, maxTotalMs: UInt64?,
        onDelta: @Sendable (_ piece: String, _ soFar: String) -> Void,
        onWaiting: @Sendable (_ position: UInt64?, _ estimatedWaitMs: UInt64?) -> Void
    ) async throws -> ChatOutcome {
        guard !forgettingAll, !forgetting.contains(hostId) else { throw Self.notPaired }
        guard busy[hostId] == nil else {
            throw HostError(code: "invalid_input", message: "A chat with this host is already running.")
        }
        if let at = stoppedEarlier.firstIndex(of: requestId) {
            stoppedEarlier.remove(at: at)
            return Self.stoppedEarly
        }
        busy[hostId] = requestId
        // The key this chat uses: a mark is only for the pairing it was sent under.
        let key = (try? keys(for: hostId).load()) ?? nil
        defer {
            busy[hostId] = nil
            answers[hostId] = nil
            stopped.remove(hostId)
        }
        var mayConnectAgain = open[hostId] != nil
        while true {
            do {
                let link = try await link(to: hostId)
                if stopped.contains(hostId) { return Self.stoppedEarly }
                let answer = try await link.chat(
                    bodyJson: bodyJson, maxWaitMs: maxWaitMs, maxTotalMs: maxTotalMs)
                answers[hostId] = answer
                if stopped.contains(hostId) { answer.cancel() }
                let outcome = await read(answer, from: hostId, key: key, onDelta: onDelta, onWaiting: onWaiting)
                if outcome.text.isEmpty, let problem = outcome.problem, problem.code != "cancelled" {
                    throw problem
                }
                return outcome
            } catch OmlError.ConnectionLost where mayConnectAgain, OmlError.ClosedByHost where mayConnectAgain {
                mayConnectAgain = false
                await drop(hostId)
            } catch {
                if stopped.contains(hostId) { return Self.stoppedEarly }
                // Nothing is forgotten here, whatever the error: `needsPairingAgain` tells
                // the app, and the app calls `forget` when its user has been told. An error
                // the host answered with came over a connection that works.
                switch error {
                case OmlError.Cancelled, OmlError.Host: break
                default: await drop(hostId)
                }
                let failure = HostError(error)
                if failure.needsPairingAgain { markNeedsPairingAgain(hostId, key: key) }
                throw failure
            }
        }
    }

    private static var notPaired: HostError {
        HostError(code: "not_paired", message: "This app is not paired with that host.", needsPairingAgain: true)
    }

    /// Stopped before the host began to answer.
    private static var stoppedEarly: ChatOutcome {
        ChatOutcome(
            text: "", complete: false, problem: HostError(OmlError.Cancelled),
            timings: Timings(connectMs: 0, firstByteMs: 0, totalMs: 0, queueEstimateMs: nil))
    }

    private func read(
        _ answer: ChatAnswer, from hostId: String, key: Data?,
        onDelta: @Sendable (String, String) -> Void,
        onWaiting: @Sendable (UInt64?, UInt64?) -> Void
    ) async -> ChatOutcome {
        var outcome = ChatOutcome(text: "", complete: false, timings: answer.timings())
        do {
            while let event = try await answer.next() {
                switch event {
                case let .waiting(position, estimatedWaitMs):
                    onWaiting(position, estimatedWaitMs)
                case let .chunk(text, json):
                    if let chunk = try? JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any] {
                        if let model = chunk["model"] as? String { outcome.model = model }
                        if let usage = chunk["usage"] as? [String: Any],
                            let data = try? JSONSerialization.data(withJSONObject: usage)
                        {
                            outcome.usageJson = String(decoding: data, as: UTF8.self)
                        }
                    }
                    if let text, !text.isEmpty {
                        outcome.text += text
                        onDelta(text, outcome.text)
                    }
                }
            }
            outcome.complete = true
            try? touch(hostId)
        } catch {
            // What arrived stays. After Stop the connection is still good; after anything
            // else the next request starts with a new one.
            if case OmlError.Cancelled = error {} else { await drop(hostId) }
            let problem = HostError(error)
            if problem.needsPairingAgain { markNeedsPairingAgain(hostId, key: key) }
            outcome.problem = problem
        }
        outcome.timings = answer.timings()
        return outcome
    }

    /// Stops the chat that is running with this host; with `requestId`, only if it is that
    /// one. `chat` then returns what arrived. A stop by name that arrives before its chat
    /// stops that chat when it begins.
    public func stopChat(hostId: String, requestId: String? = nil) {
        guard let running = busy[hostId], requestId == nil || requestId == running else {
            // Not running: either it is over, or it has not begun here yet.
            if let requestId, busy[hostId] == nil, !stoppedEarlier.contains(requestId) {
                if stoppedEarlier.count >= Self.stoppedEarlierLimit { stoppedEarlier.removeFirst() }
                stoppedEarlier.append(requestId)
            }
            return
        }
        stopped.insert(hostId)
        answers[hostId]?.cancel()
    }

    /// Closes every connection, for example when the app goes away. Nothing is forgotten.
    public func close() async {
        for hostId in Array(open.keys) { await drop(hostId) }
    }

    // MARK: Connections

    private func link(to hostId: String) async throws -> HostLink {
        let host = try saved().first(where: { $0.id == hostId })
        if let kept = open[hostId] {
            // A kept connection is used only while the host is still in the list.
            if host != nil { return kept.link }
            await drop(hostId)
            throw Self.notPaired
        }
        guard let host, let key = try keys(for: hostId).load() else { throw Self.notPaired }
        let client = try await OmlClient.start(secretKey: key)
        do {
            let link = try await client.connect(hostId: host.id, addresses: host.addresses)
            guard try keys(for: hostId).load() == key else {
                // Forgotten or paired again while connecting: this key is no longer the one.
                throw Self.notPaired
            }
            if let other = open[hostId] {
                // Another request connected meanwhile: one connection per host is enough.
                await client.close()
                return other.link
            }
            open[hostId] = (client, link)
            return link
        } catch {
            await client.close()
            throw error
        }
    }

    /// Closes the connection to a host and the client under it. iOS can take a suspended
    /// app's sockets away, and a client keeps its own, so the next request starts afresh.
    private func drop(_ hostId: String) async {
        guard let kept = open.removeValue(forKey: hostId) else { return }
        await kept.client.close()
    }

    private func touch(_ hostId: String) throws {
        var hosts = try saved()
        guard let at = hosts.firstIndex(where: { $0.id == hostId }) else { return }
        hosts[at].lastReachedAt = UInt64(Date().timeIntervalSince1970)
        hosts[at].needsPairingAgain = false
        try save(hosts)
    }

    /// Marks a host whose call said to pair again. The error the call ends with already
    /// tells the app; if the list cannot be read or written here, that error stays the one
    /// reported, and the next call that reads the list reports `storage`. Only while the
    /// host's key is still `key`, the one the call used: a host paired again meanwhile is
    /// not marked by a call made under its old pairing.
    private func markNeedsPairingAgain(_ hostId: String, key: Data?) {
        guard let key, (try? keys(for: hostId).load()) == key else { return }
        guard var hosts = try? saved(), let at = hosts.firstIndex(where: { $0.id == hostId }),
            !hosts[at].needsPairingAgain
        else { return }
        hosts[at].needsPairingAgain = true
        try? save(hosts)
    }
}
