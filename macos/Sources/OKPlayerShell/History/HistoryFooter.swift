import SwiftUI

struct HistoryFooter: View {
    let privateSession: Bool
    var onBack: (() -> Void)?
    var inline = false
    let settings: () -> Void

    private var status: Text {
        Text(privateSession ? "Private session" : "Recording history")
    }

    var body: some View {
        ZStack {
            if onBack != nil {
                status
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            HStack {
                if let onBack {
                    HistoryButton("footer-navigation", action: onBack) {
                        Label("Home", systemImage: "house")
                            .contentShape(Rectangle())
                    }
                } else {
                    Label {
                        status
                    } icon: {
                        Image(systemName: privateSession ? "eye.slash" : "clock")
                    }
                    .font(.callout)
                    .historyBounds("recording-status")
                }
                Spacer()
                HistoryButton("footer-settings", action: settings) {
                    // A plain-style button hit-tests only the symbol's opaque
                    // strokes; the whole 28-point square must take the click.
                    Image(systemName: "gearshape")
                        .frame(width: 28, height: 28)
                        .contentShape(Rectangle())
                }
                .accessibilityLabel("Settings")
                .help("Settings")
            }
            .buttonStyle(.plain)
            .foregroundStyle(.secondary)
            .padding(.horizontal, 24)
        }
        .frame(maxWidth: .infinity)
        .frame(height: 42)
        .overlay(alignment: .top) { if !inline { Divider() } }
        .historyBounds("footer")
    }
}

/// Exposes a mounted SwiftUI control's action and geometry to the hosted verifier.
struct HistoryControl: Equatable {
    let frame: CGRect
    var activate: (() -> Void)?
    /// The object that `activate` works on. Two actions cannot be compared, and SwiftUI reports only what has
    /// changed: without this, a reloaded row in the same place would keep the action of the row before.
    var owner: ObjectIdentifier?

    static func == (left: Self, right: Self) -> Bool {
        left.frame == right.frame && (left.activate == nil) == (right.activate == nil) && left.owner == right.owner
    }
}

struct HistoryBoundsKey: PreferenceKey {
    static let defaultValue: [String: HistoryControl] = [:]

    static func reduce(value: inout [String: HistoryControl], nextValue: () -> [String: HistoryControl]) {
        value.merge(nextValue(), uniquingKeysWith: { _, next in next })
    }
}

struct HistoryButton<Label: View>: View {
    let id: String
    let owner: AnyObject?
    let action: () -> Void
    let label: () -> Label

    init(_ id: String, owner: AnyObject? = nil, action: @escaping () -> Void,
         @ViewBuilder label: @escaping () -> Label) {
        self.id = id
        self.owner = owner
        self.action = action
        self.label = label
    }

    var body: some View {
        Button(action: action, label: label)
            .historyBounds(id, action: action, owner: owner)
    }
}

extension View {
    func historyBounds(_ id: String, action: (() -> Void)? = nil, owner: AnyObject? = nil) -> some View {
        background {
            GeometryReader { proxy in
                Color.clear.preference(key: HistoryBoundsKey.self,
                                       value: [id: HistoryControl(frame: proxy.frame(in: .named("history-surface")),
                                                                  activate: action,
                                                                  owner: owner.map(ObjectIdentifier.init))])
            }
            .allowsHitTesting(false)
        }
    }
}
