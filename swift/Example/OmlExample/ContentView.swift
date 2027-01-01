import SwiftUI

struct ContentView: View {
    @StateObject private var session = Session()
    @State private var offer = ""
    @State private var draft = ""

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 16) {
                // Above the rest, where the keyboard can't cover it.
                if let problem = session.problem {
                    Text(problem).foregroundStyle(.red)
                    if session.unreachable, let settings = URL(string: UIApplication.openSettingsURLString) {
                        Button("Open Settings") { UIApplication.shared.open(settings) }
                    }
                }
                switch session.step {
                case .start:
                    Text("Paste the pairing offer the host shows.")
                    TextField("Offer", text: $offer, axis: .vertical)
                        .textFieldStyle(.roundedBorder)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .lineLimit(3...6)
                    Button("Read offer") { session.read(offer: offer) }
                        .disabled(offer.isEmpty)
                case let .confirm(text, info):
                    Text("Pair with this host?").font(.headline)
                    LabeledContent("Name (not verified)", value: shortName(info.hostName))
                    LabeledContent("Host id", value: String(info.hostId.prefix(16)) + "…")
                    Text("Go on only if you started pairing on that host yourself.")
                        .foregroundStyle(.secondary)
                    HStack {
                        Button("Pair") {
                            offer = ""
                            Task { await session.pair(offer: text) }
                        }
                        .buttonStyle(.borderedProminent)
                        Button("Cancel", role: .cancel) { session.backToStart() }
                    }
                case .asking:
                    ProgressView("Asking the host")
                case let .comparing(phrase):
                    Text("Check phrase").font(.headline)
                    Text(phrase).font(.title2.monospaced()).textSelection(.enabled)
                    Text("Approve on the host only if it shows the same phrase.")
                        .foregroundStyle(.secondary)
                    ProgressView("Waiting for the host")
                    Button("Cancel", role: .cancel) { Task { await session.giveUpPairing() } }
                case .paired:
                    chat
                }
                Spacer(minLength: 0)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding()
            .navigationTitle("Open Model Link")
            .toolbar {
                if session.step == .paired {
                    Button("Forget host", role: .destructive) { session.forget() }
                }
            }
        }
    }

    /// The host chose its name: at most 40 characters of it are shown.
    private func shortName(_ name: String?) -> String {
        guard let name, !name.isEmpty else { return "No name" }
        return name.count > 40 ? String(name.prefix(40)) + "…" : name
    }

    @ViewBuilder private var chat: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                ForEach(Array(session.messages.enumerated()), id: \.offset) { _, message in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(message.role == "user" ? "You" : "Model")
                            .font(.caption).foregroundStyle(.secondary)
                        Text(message.content)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        HStack {
            TextField("Message", text: $draft).textFieldStyle(.roundedBorder)
            if session.answering {
                Button("Stop") { session.stopAnswer() }
            } else {
                Button("Send") {
                    let text = draft
                    draft = ""
                    // Not answered: the text goes back into the field.
                    Task { if await !session.send(text), draft.isEmpty { draft = text } }
                }
                .disabled(draft.isEmpty)
            }
        }
    }
}
