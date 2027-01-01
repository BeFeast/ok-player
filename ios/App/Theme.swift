import RemoteKit
import SwiftUI
import UIKit

extension Color {
    /// A role of brand/palette.json; follows light and dark.
    init(_ role: PaletteRole) {
        self.init(uiColor: UIColor { traits in
            let value = traits.userInterfaceStyle == .dark ? role.srgb.dark : role.srgb.light
            return UIColor(red: CGFloat(value >> 16 & 255) / 255, green: CGFloat(value >> 8 & 255) / 255, blue: CGFloat(value & 255) / 255, alpha: 1)
        })
    }
}

enum PlatformIcon {
    static func name(_ platform: String) -> String {
        switch platform {
        case "macos": return "laptopcomputer"
        case "ios": return "iphone"
        case "tvos", "androidtv": return "tv"
        default: return "desktopcomputer"
        }
    }
}

struct FilledButton: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.headline)
            .foregroundStyle(Color(.onAccent))
            .padding(.horizontal, 24)
            .frame(minHeight: 48)
            .background(Color(.accent), in: Capsule())
            .opacity(configuration.isPressed ? 0.7 : 1)
    }
}

/// A centred icon, a title, a sentence and what the user can do about it.
struct MessageView<Actions: View>: View {
    var icon: String
    var title: String
    var detail: String
    @ViewBuilder var actions: Actions

    var body: some View {
        // With large type it can be taller than the screen.
        ViewThatFits(in: .vertical) {
            message.frame(maxHeight: .infinity)
            ScrollView { message }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var message: some View {
        VStack(spacing: 12) {
            Image(systemName: icon)
                .font(.system(size: 44))
                .foregroundStyle(Color(.link))
                .padding(.bottom, 4)
                .accessibilityHidden(true)
            Text(title).font(.title3.bold()).foregroundStyle(Color(.text))
            Text(detail).font(.body).foregroundStyle(Color(.textMuted))
            actions.padding(.top, 12)
        }
        .fixedSize(horizontal: false, vertical: true)
        .multilineTextAlignment(.center)
        .padding(32)
        .frame(maxWidth: .infinity)
    }
}

extension RemoteProblem {
    var icon: String {
        switch self {
        case .localNetworkDenied: return "network.slash"
        case .noPlayers, .searchFailed: return "magnifyingglass"
        case .unreachable: return "wifi.exclamationmark"
        case .notListening: return "powersleep"
        case .privateSession: return "eye.slash"
        case .pairAgain: return "lock.open"
        case .unavailable: return "person.crop.circle.badge.exclamationmark"
        case .updateNeeded, .updatePlayer: return "arrow.down.app"
        case .anotherDevice: return "exclamationmark.shield"
        case .busy: return "hourglass"
        case .wrongPlayer, .other: return "exclamationmark.triangle"
        }
    }
}

struct ProblemView: View {
    @Environment(AppModel.self) private var model
    var problem: RemoteProblem
    var retry: () -> Void

    var body: some View {
        MessageView(icon: problem.icon, title: problem.title, detail: problem.detail) {
            switch problem {
            case .localNetworkDenied:
                Button("Open iPhone Settings", action: AppModel.openSystemSettings).buttonStyle(FilledButton())
                choose
            case .noPlayers:
                Button("Choose a Player") { model.openSettings() }.buttonStyle(FilledButton())
            case .pairAgain, .anotherDevice:
                Button("Pair again") { model.pairAgain() }.buttonStyle(FilledButton())
            case .wrongPlayer, .searchFailed:
                Button("Choose a Player") { model.openSettings() }.buttonStyle(FilledButton())
            case .updateNeeded, .updatePlayer:
                choose
            default:
                // With a library, the line above the tabs has this button on every page.
                if problem.mayBeClosed, model.tabs.isEmpty, let tv = model.closedTV {
                    OpenTVButton(tv: tv).buttonStyle(FilledButton())
                    Button("Try again", action: retry).frame(minHeight: 44)
                } else {
                    Button("Try again", action: retry).buttonStyle(FilledButton())
                }
                choose
            }
        }
    }

    /// Another player, or this phone itself.
    private var choose: some View { Button("Choose another player") { model.openSettings() }.frame(minHeight: 44) }
}
