import Foundation
import OpenModelLink

/// What the example asks a host for: one chat capability.
let exampleManifest = """
    {
      "oml": "0.1",
      "app": { "name": "Open Model Link example" },
      "purpose": "Shows pairing and a chat from an iPhone app.",
      "capabilities": [
        { "id": "chat", "type": "chat", "purpose": "Answers what you type." }
      ]
    }
    """

/// A chat request for `capability`, without `stream`: the library adds that.
func chatBody(capability: String, messages: [(role: String, content: String)]) throws -> String {
    let body: [String: Any] = [
        "model": capability,
        "messages": messages.map { ["role": $0.role, "content": $0.content] },
    ]
    return String(decoding: try JSONSerialization.data(withJSONObject: body), as: UTF8.self)
}

/// The paired host, as the app saves it. The key is not here: it is in the Keychain.
struct SavedHost: Codable, Equatable {
    var id: String
    var addresses: [String]
}

/// An error in words for the screen. The messages are the library's own, or the host's
/// sentence, which the library has cleaned and cut; the host's details are never shown.
func words(for error: Error) -> String {
    guard let error = error as? OmlError else { return "Something went wrong on this device." }
    switch error {
    case let .Host(kind, _, message, _, _): return "The host said (\(kind)): \(message)"
    case let .OfferInvalid(message), let .InvalidInput(message), let .Protocol(message):
        return message
    case .Unreachable:
        // A refused local-network permission gives no error of its own: the host just can't
        // be reached. So the screen names both causes.
        return "The host can't be reached. Check that this iPhone and the host are on the same"
            + " network, and that this app may use the local network (Settings > Privacy &"
            + " Security > Local Network)."
    case .OfferExpired: return "The pairing offer has expired."
    case .RelayNotSupported: return "The offer needs a relay, which this app doesn't use."
    case .ClosedByHost: return "The host closed the connection without an answer."
    case .ConnectionLost: return "The connection to the host was lost."
    case .CutOff: return "The answer was cut off."
    case .TimedOut: return "The host sent nothing for too long."
    case .Cancelled: return "Stopped."
    }
}

/// One pairing and one conversation. Each step is a state the screen shows.
@MainActor
final class Session: ObservableObject {
    enum Step: Equatable {
        case start
        /// The offer was read: the host's name, which nothing has verified yet.
        case confirm(offer: String, info: OfferInfo)
        /// The request is on its way to the host.
        case asking
        /// The host has it: the person compares this phrase with the one the host shows.
        case comparing(phrase: String)
        case paired
    }

    @Published private(set) var step: Step = .start
    @Published private(set) var problem: String? {
        didSet { if problem == nil { unreachable = false } }
    }
    /// The last problem was a host that can't be reached: the screen then offers Settings.
    @Published private(set) var unreachable = false
    @Published private(set) var messages: [(role: String, content: String)] = []
    @Published private(set) var answering = false

    private let keys = KeyStore(service: "org.openmodellink.example.oml", account: "host")
    private let savedAt = FileManager.default
        .urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        .appendingPathComponent("host.json")
    private var client: OmlClient?
    /// Counts "Forget host", so that work begun before one can tell.
    private var forgotten = 0
    private var pairing: Pairing?
    private var link: HostLink?
    private var answer: ChatAnswer?

    init() {
        guard savedHost() != nil else { return }
        // The file can be on a device the key never was (a restored backup): the key stays
        // on the device it was made on. Without it the host would not know this app.
        do {
            if try keys.load() != nil {
                step = .paired
            } else {
                try? FileManager.default.removeItem(at: savedAt)
                problem = "The key for the saved host is not on this device. Pair again."
            }
        } catch {
            // The Keychain could not be asked, which is not the same as no key: the saved
            // host stays, and sending tries the Keychain again.
            step = .paired
            problem = "The key could not be read from the Keychain just now."
        }
    }

    private func savedHost() -> SavedHost? {
        (try? Data(contentsOf: savedAt)).flatMap { try? JSONDecoder().decode(SavedHost.self, from: $0) }
    }

    private func started(with key: Data) async throws -> OmlClient {
        if let client { return client }
        let before = forgotten
        let new = try await OmlClient.start(secretKey: key)
        guard before == forgotten else {
            // Forgotten while starting: this client is not kept and dials nobody.
            await new.close()
            throw OmlError.Cancelled
        }
        client = new
        return new
    }

    /// Reads a scanned or pasted offer. Nothing is sent yet.
    func read(offer text: String) {
        problem = nil
        do {
            step = .confirm(offer: text, info: try parseOffer(text: text))
        } catch {
            problem = "That is not a pairing offer. \(words(for: error))"
        }
    }

    func backToStart() {
        guard case .confirm = step else { return }
        step = .start
    }

    /// The person chose to go on with the host of the offer.
    func pair(offer text: String) async {
        guard case .confirm = step else { return }
        problem = nil
        step = .asking
        do {
            // A new key for a new host, made only here.
            let pairing = try await started(with: try keys.loadOrCreate())
                .pair(offerText: text, manifestJson: exampleManifest)
            self.pairing = pairing
            step = .comparing(phrase: pairing.phrase())
            let outcome = try await pairing.wait()
            guard self.pairing === pairing else { return }  // given up meanwhile
            self.pairing = nil
            switch outcome {
            case .approved:
                link = pairing.link()
                step = .paired
                do {
                    let host = SavedHost(id: pairing.hostId(), addresses: pairing.addresses())
                    try FileManager.default.createDirectory(
                        at: savedAt.deletingLastPathComponent(), withIntermediateDirectories: true)
                    try JSONEncoder().encode(host).write(
                        to: savedAt, options: [.atomic, .completeFileProtection])
                } catch {
                    problem = "Paired, but the host could not be saved on this device. "
                        + "It works until the app closes; then pair again."
                }
            case .refused:
                step = .start
                problem = "The host refused."
            case .expired:
                step = .start
                problem = "Nobody answered on the host in time."
            }
        } catch {
            guard step == .asking || pairing != nil else { return }
            pairing = nil
            step = .start
            problem = "Pairing failed. \(words(for: error))"
            noteIfUnreachable(error)
        }
    }

    /// The person gave up while the host was asked: the host is told, so its request ends.
    func giveUpPairing() async {
        guard let pairing else { return }
        self.pairing = nil
        step = .start
        try? await pairing.abandon()
    }

    private func noteIfUnreachable(_ error: Error) {
        if case OmlError.Unreachable = error { unreachable = true }
    }

    /// Sends what the person typed and shows the answer as it arrives. False when nothing
    /// was answered: the conversation is then as it was before.
    func send(_ text: String) async -> Bool {
        guard step == .paired, !answering else { return false }
        problem = nil
        let before = messages
        messages.append(("user", text))
        answering = true
        defer {
            answering = false
            answer = nil
        }
        // A link kept from an earlier message may have ended since: the app was in the
        // background, or the host was restarted. Then one new connection is made, and only
        // what happens on that one says whether the app is still paired.
        var mayConnectAgain = link != nil
        while true {
            do {
                return try await ask()
            } catch OmlError.Cancelled {
                // The person pressed Stop: what arrived stays, and the link is still good.
                return step == .paired
            } catch OmlError.ConnectionLost where mayConnectAgain, OmlError.ClosedByHost where mayConnectAgain {
                guard step == .paired else { return false }  // forgotten meanwhile
                mayConnectAgain = false
                await startAfresh()
                guard step == .paired else { return false }
            } catch let error as OmlError where needsPairingAgain(error: error) {
                forget()
                problem = "This app is no longer paired with the host. Pair again."
                return false
            } catch {
                guard step == .paired else { return false }
                // An error the host answered with came over a connection that works.
                if case OmlError.Host = error {} else { await startAfresh() }
                guard step == .paired else { return false }  // forgotten while closing
                if messages.count == before.count + 2, messages.last?.content.isEmpty == false {
                    // Part of the answer arrived, for example before the app went to the
                    // background: it stays, marked as not complete.
                    if case OmlError.CutOff = error {
                        problem = "The answer is not complete: the connection ended."
                    } else {
                        problem = "The answer is not complete. \(words(for: error))"
                    }
                    return true
                }
                messages = before
                problem = "No answer. \(words(for: error))"
                noteIfUnreachable(error)
                return false
            }
        }
    }

    /// Drops the link and the client under it, so that the next message starts with new
    /// ones. iOS can take a suspended app's sockets away, and a client keeps its own.
    private func startAfresh() async {
        let old = client
        (client, link) = (nil, nil)
        await old?.close()
    }

    /// One try: connects if there is no link, asks, and reads the answer to its end.
    private func ask() async throws -> Bool {
        if link == nil {
            guard let host = savedHost(), let key = try keys.load() else {
                try forgetAll()
                problem = "This app is not paired with a host any more. Pair again."
                return false
            }
            let new = try await started(with: key).connect(hostId: host.id, addresses: host.addresses)
            // Forgotten while connecting: the new link is not kept and nothing is sent.
            guard step == .paired else {
                await startAfresh()
                return false
            }
            link = new
        }
        guard step == .paired, let link else { return false }
        let stream = try await link.chat(
            bodyJson: try chatBody(capability: "chat", messages: messages),
            maxWaitMs: nil, maxTotalMs: 600_000)
        guard step == .paired else {  // forgotten while the request was on its way
            stream.cancel()
            return false
        }
        answer = stream
        messages.append(("assistant", ""))
        while let event = try await stream.next() {
            guard step == .paired, !messages.isEmpty else { return false }  // forgotten meanwhile
            if case let .chunk(piece, _) = event, let piece {
                messages[messages.count - 1].content += piece
            }
        }
        return true
    }

    func stopAnswer() {
        answer?.cancel()
    }

    /// Drops the host and the key from this device. The host still lists the app until its
    /// user revokes it there.
    func forget() {
        do {
            try forgetAll()
            problem = nil
        } catch {
            problem = nil
            problem = "The key could not be removed from the Keychain. It is still on this device."
        }
    }

    private func forgetAll() throws {
        forgotten += 1
        answer?.cancel()
        let old = client
        Task { await old?.close() }
        (client, pairing, link, messages, step) = (nil, nil, nil, [], .start)
        try? FileManager.default.removeItem(at: savedAt)
        try keys.delete()
    }
}
