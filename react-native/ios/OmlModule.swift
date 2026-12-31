import ExpoModulesCore
import Foundation

#if canImport(OpenModelLink)
    import OpenModelLink
#endif

/// The native half of `react-native-oml`: `PairedHosts` from the Swift package, in values
/// JavaScript can take. Keys are made, kept and used on this side only: no function here
/// takes or returns one. Errors of the protocol come back as `["error": …]` rather than as
/// rejections, so that their fields arrive whole. A value that is absent is left out.
public class OmlModule: Module {
    /// One for the whole app: it owns the connections.
    private static let shared: PairedHosts = {
        let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        let id = Bundle.main.bundleIdentifier ?? "app"
        return PairedHosts(
            directory: support.appendingPathComponent("OpenModelLink", isDirectory: true),
            keychainService: "\(id).openmodellink")
    }()
    private var hosts: PairedHosts { Self.shared }

    public func definition() -> ModuleDefinition {
        Name("OmlClient")

        Events("onPairing", "onChatDelta", "onChatWaiting")

        Function("parseOffer") { (text: String) -> [String: Any] in
            do {
                let offer = try parseOffer(text: text)
                return Self.present([
                    "hostName": offer.hostName, "hostId": offer.hostId,
                    "expiresAt": Double(offer.expiresAt),
                ])
            } catch {
                return ["error": Self.fields(of: HostError(error))]
            }
        }

        AsyncFunction("pair") { (pairingId: String, offerText: String, manifestJson: String, promise: Promise) in
            let hosts = self.hosts
            Task { [weak self] in
                await hosts.pair(offerText: offerText, manifestJson: manifestJson) { step in
                    switch step {
                    case let .checkPhrase(phrase):
                        self?.sendEvent("onPairing", ["pairingId": pairingId, "state": "checkPhrase", "phrase": phrase])
                    case let .paired(host):
                        self?.sendEvent(
                            "onPairing", ["pairingId": pairingId, "state": "paired", "host": Self.fields(of: host)])
                    case let .failed(error):
                        self?.sendEvent(
                            "onPairing", ["pairingId": pairingId, "state": "failed", "error": Self.fields(of: error)])
                    }
                }
                promise.resolve(nil)
            }
        }

        AsyncFunction("cancelPairing") { (promise: Promise) in
            let hosts = self.hosts
            Task {
                await hosts.cancelPairing()
                promise.resolve(nil)
            }
        }

        AsyncFunction("hosts") { (promise: Promise) in
            let hosts = self.hosts
            Task {
                do {
                    promise.resolve(try await hosts.list().map(Self.fields(of:)))
                } catch {
                    promise.resolve(["error": Self.fields(of: HostError(error))])
                }
            }
        }

        AsyncFunction("forget") { (hostId: String, promise: Promise) in
            let hosts = self.hosts
            Task {
                do {
                    promise.resolve(["toldHost": try await hosts.forget(hostId: hostId)])
                } catch {
                    promise.resolve(["error": Self.fields(of: HostError(error))])
                }
            }
        }

        AsyncFunction("forgetAll") { (promise: Promise) in
            let hosts = self.hosts
            Task {
                do {
                    try await hosts.forgetAll()
                    promise.resolve([String: Any]())
                } catch {
                    promise.resolve(["error": Self.fields(of: HostError(error))])
                }
            }
        }

        AsyncFunction("chat") {
            (requestId: String, hostId: String, bodyJson: String, maxWaitMs: Double?, maxTotalMs: Double?,
                promise: Promise) in
            let hosts = self.hosts
            Task { [weak self] in
                do {
                    let outcome = try await hosts.chat(
                        hostId: hostId, requestId: requestId, bodyJson: bodyJson,
                        maxWaitMs: Self.milliseconds(maxWaitMs), maxTotalMs: Self.milliseconds(maxTotalMs),
                        onDelta: { piece, _ in
                            // Only the new piece crosses: the whole text each time would be
                            // quadratic work for a long answer.
                            self?.sendEvent("onChatDelta", ["requestId": requestId, "piece": piece])
                        },
                        onWaiting: { position, estimatedWaitMs in
                            self?.sendEvent(
                                "onChatWaiting",
                                Self.present([
                                    "requestId": requestId, "position": position.map { Double($0) },
                                    "estimatedWaitMs": estimatedWaitMs.map { Double($0) },
                                ]))
                        })
                    promise.resolve(
                        Self.present([
                            "text": outcome.text, "complete": outcome.complete,
                            "problem": outcome.problem.map(Self.fields(of:)),
                            "model": outcome.model, "usageJson": outcome.usageJson,
                            "timings": Self.present([
                                "connectMs": Double(outcome.timings.connectMs),
                                "firstByteMs": Double(outcome.timings.firstByteMs),
                                "totalMs": Double(outcome.timings.totalMs),
                                "queueEstimateMs": outcome.timings.queueEstimateMs.map { Double($0) },
                            ]),
                        ]))
                } catch {
                    promise.resolve(["error": Self.fields(of: HostError(error))])
                }
            }
        }

        AsyncFunction("stopChat") { (hostId: String, requestId: String, promise: Promise) in
            let hosts = self.hosts
            Task {
                await hosts.stopChat(hostId: hostId, requestId: requestId)
                promise.resolve(nil)
            }
        }
    }

    /// A dictionary for JavaScript: a value that is not there is left out, and arrives as
    /// `undefined`.
    private static func present(_ fields: [String: Any?]) -> [String: Any] {
        fields.compactMapValues { $0 }
    }

    /// A limit from JavaScript in whole milliseconds. The JavaScript side refuses what is
    /// not a number from zero up, so the bounds here only keep the conversion from trapping.
    private static func milliseconds(_ value: Double?) -> UInt64? {
        guard let value else { return nil }
        return value.isNaN ? 0 : UInt64(min(max(0, value), 9_007_199_254_740_991))
    }

    private static func fields(of host: PairedHost) -> [String: Any] {
        // The addresses stay on this side: JavaScript names a host by its id.
        present([
            "id": host.id, "name": host.name, "pairedAt": Double(host.pairedAt),
            "lastReachedAt": host.lastReachedAt.map { Double($0) },
            "needsPairingAgain": host.needsPairingAgain,
        ])
    }

    private static func fields(of error: HostError) -> [String: Any] {
        present([
            "code": error.code, "message": error.message,
            "needsPairingAgain": error.needsPairingAgain,
            "status": error.status.map { Int($0) }, "param": error.param,
            "detailsJson": error.detailsJson,
        ])
    }
}
