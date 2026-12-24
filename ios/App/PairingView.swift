import RemoteKit
import SwiftUI

struct PairingView: View {
    @Environment(AppModel.self) private var model
    @State var pairing: Pairing
    @State private var attempt = 0
    @State private var text = ""
    @FocusState private var focused: Bool

    var body: some View {
        Group {
            switch pairing.phase {
            case .starting:
                VStack(spacing: 16) {
                    ProgressView().controlSize(.large)
                    Text("Connecting to \(pairing.name)…").foregroundStyle(Color(.textMuted))
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            case .enterCode(let expires), .checking(let expires): entry(expires)
            case .failed(let title, let detail):
                MessageView(icon: "lock.trianglebadge.exclamationmark", title: title, detail: detail) {
                    Button("Try again") { attempt += 1 }.buttonStyle(FilledButton())
                }
            case .done: Color.clear
            }
        }
        .background(Color(.canvas).ignoresSafeArea())
        .navigationTitle("Pair")
        .navigationBarTitleDisplayMode(.inline)
        .task(id: attempt) {
            text = ""
            await pairing.start(clientName: AppModel.phoneName)
        }
        .onDisappear { Task { await pairing.cancel() } }
        .onChange(of: pairing.phase, initial: true) { _, phase in
            if case .done(let player) = phase { model.use(player) }
            if case .enterCode = phase { focused = true }
        }
    }

    private func entry(_ expires: Date) -> some View {
        VStack(spacing: 20) {
            Text("Enter the code").font(.title2.bold()).foregroundStyle(Color(.text))
            Text("\(pairing.name) shows six digits on its screen.").foregroundStyle(Color(.textMuted))
            digits
            if let hint = pairing.hint { Text(hint).foregroundStyle(Color(.danger)).accessibilityIdentifier("hint") }
            TimelineView(.periodic(from: .now, by: 1)) { context in
                let left = max(0, Int(expires.timeIntervalSince(context.date).rounded(.up)))
                Text("The code works for \(left) s").font(.footnote).monospacedDigit().foregroundStyle(Color(.textMuted))
                    .onChange(of: left) { if left == 0 { pairing.expire() } }
            }
            Spacer()
        }
        .multilineTextAlignment(.center)
        .padding(.horizontal, 24)
        .padding(.top, 40)
        .frame(maxWidth: .infinity)
    }

    private var digits: some View {
        let shown = Array(text)
        return HStack(spacing: 8) {
            ForEach(0..<Pairing.digits, id: \.self) { index in
                Text(index < shown.count ? String(shown[index]) : " ")
                    .font(.title.monospacedDigit().weight(.semibold))
                    .foregroundStyle(Color(.text))
                    .frame(maxWidth: 48, minHeight: 58)
                    .background(Color(.surface), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay {
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .strokeBorder(Color(index == shown.count && focused ? .focus : .borderSubtle), lineWidth: index == shown.count && focused ? 2 : 1)
                    }
            }
        }
        .accessibilityHidden(true)
        // The real field lies over the boxes, invisible, so paste and VoiceOver work.
        .overlay {
            TextField("", text: $text)
                .keyboardType(.numberPad)
                .textContentType(.oneTimeCode)
                .focused($focused)
                .foregroundStyle(.clear)
                .tint(.clear)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .contentShape(Rectangle())
                .accessibilityLabel("Six digits")
                .accessibilityIdentifier("code")
        }
        .onChange(of: text) { _, typed in
            let clean = String(typed.filter { $0.isASCII && $0.isNumber }.prefix(Pairing.digits))
            if clean != typed { text = clean; return }
            guard clean != pairing.code else { return }
            Task { await pairing.type(clean) }
        }
        .onChange(of: pairing.code) { _, code in if code.isEmpty { text = "" } }
    }
}
