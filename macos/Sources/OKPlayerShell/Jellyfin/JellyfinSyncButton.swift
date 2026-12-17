import SwiftUI

enum JellyfinSharing {
    static let label = "Sync playback progress"
    static let title = "Share playback progress with Jellyfin?"
    static let detail = "When you stop watching, OK Player will send your position and watched status to this Jellyfin profile for verified single editions. Private sessions and short replays are excluded."
}

/// The Library header is available even when the account menu is closed.
struct JellyfinSyncButton: View {
    let library: JellyfinLibrary
    @State private var confirming = false
    @State private var epoch = -1

    var body: some View {
        Button {
            if library.syncEnabled {
                library.setSyncEnabled(false, for: library.consentEpoch)
            } else {
                epoch = library.consentEpoch
                confirming = true
            }
        } label: {
            Label(library.syncEnabled ? "Sync on" : "Sync off",
                  systemImage: "arrow.triangle.2.circlepath")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(library.syncEnabled ? PaletteRole.link.swiftUI : PaletteRole.textMuted.swiftUI)
                .padding(.horizontal, 10).frame(height: 27)
                .background(PaletteRole.surfaceRaised.swiftUI, in: RoundedRectangle(cornerRadius: 8))
        }
        .buttonStyle(.plain)
        .disabled(!library.canChangeSync || library.revokePending)
        .accessibilityIdentifier("jellyfin.home.sync")
        .accessibilityAddTraits(.isToggle)
        .accessibilityLabel(JellyfinSharing.label)
        .accessibilityValue(library.syncEnabled ? "On" : "Off")
        .help(library.reportingSummary)
        .alert(JellyfinSharing.title, isPresented: $confirming) {
            Button("Cancel", role: .cancel) {}
            Button("Allow") { library.setSyncEnabled(true, for: epoch) }
        } message: {
            Text(JellyfinSharing.detail)
        }
        .onChange(of: library.consentEpoch) { _, _ in confirming = false }
    }
}
