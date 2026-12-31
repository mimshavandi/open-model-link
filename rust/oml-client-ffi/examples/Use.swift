// How a Swift app uses the generated interface. This file is compiled against the
// generated bindings by scripts/check-swift-bindings.sh, so it can't fall behind them. It
// is not run there: running it needs a host.

/// Pairs with the host of a scanned or pasted offer. `confirm` shows the host's name,
/// labelled as not verified, and asks the person to go on; `show` puts the check phrase on
/// screen until the answer is in.
func pair(
    key: [UInt8], offerText: String, manifestJson: String,
    confirm: (OfferInfo) async -> Bool, show: (String) -> Void
) async throws -> (hostId: String, addresses: [String])? {
    let offer = try parseOffer(text: offerText)
    guard await confirm(offer) else { return nil }
    let client = try await OmlClient.start(secretKey: Array(key).data)
    defer { Task { await client.close() } }
    let pairing = try await client.pair(offerText: offerText, manifestJson: manifestJson)
    show(pairing.phrase())
    switch try await pairing.wait() {
    case .approved:
        return (pairing.hostId(), pairing.addresses())
    case .refused, .expired:
        return nil
    }
}

/// Sends one chat request and returns the answer's text, giving each new piece to `onText`.
func ask(
    link: HostLink, bodyJson: String, onText: (String) -> Void
) async throws -> (text: String, timings: Timings) {
    let answer = try await link.chat(bodyJson: bodyJson, maxWaitMs: nil, maxTotalMs: 600_000)
    var text = ""
    do {
        while let event = try await answer.next() {
            switch event {
            case let .chunk(piece, _):
                if let piece {
                    text += piece
                    onText(piece)
                }
            case .waiting:
                break
            }
        }
    } catch let error as OmlError {
        if needsPairingAgain(error: error) {
            // Stop, and ask the person to pair again.
        }
        throw error
    }
    return (text, answer.timings())
}

import Foundation

extension Array where Element == UInt8 {
    var data: Data { Data(self) }
}
