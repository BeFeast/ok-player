import Foundation

// Wire documents for M27 native handoffs and Settings → Integration
// (`rust/crates/okp-session/src/integration.rs` and `rust/crates/okp-core/src/integration.rs`).

enum LinkOrigin: String, Codable, CaseIterable, Equatable {
    case launchServices = "launch_services"
    case commandLine = "command_line"
    case browserBridge = "browser_bridge"
    case openUrl = "open_url"
}

enum LinkAction: String, Codable, CaseIterable, Equatable {
    case open, add, next
}

struct LinkInspection: Codable, Equatable {
    var isLink: Bool
    var action: LinkAction?
    var presentsWindow: Bool
}

enum IntegrationStatusLevel: String, Codable, CaseIterable, Equatable {
    case good, warning, unavailable
}

enum IntegrationCapabilityId: String, Codable, CaseIterable, Equatable {
    case uriScheme = "uri_scheme"
    case fileAssociations = "file_associations"
    case mediaControls = "media_controls"
    case fileReveal = "file_reveal"
    case browserBridge = "browser_bridge"
    case companionHandoff = "companion_handoff"
}

struct UriSchemeProbe: Codable, Equatable {
    var bundleRegistered = false
    var handlingEnabled = true
    var defaultHandlerMatches: Bool?
}

struct FileAssociationProbe: Codable, Equatable {
    var declaredVideoTypes: UInt32 = 0
    var declaredAudioTypes: UInt32 = 0
    var declaredPlaylistTypes: UInt32 = 0
    var declaredFolderType = false
    var defaultKeyTypes: UInt32?
    var checkedKeyTypes: UInt32 = 0
}

struct MediaControlsProbe: Codable, Equatable {
    var nowPlayingActive = false
    var remoteCommandsRegistered = false
    var dockMenuAvailable = false
    var displaySleepAvailable = false
    var hostPrivilegeNote: String?
}

struct FileRevealProbe: Codable, Equatable {
    var supported = true
    var activeSourceRevealable = false
}

struct BrowserBridgeProbe: Codable, Equatable {
    var nativeHostInstalled = false
    var nativeHostExecutable = false
    var playerPathValid = false
    var configuredBrowsers: [String] = []
    var detailNote: String?
}

struct CompanionHandoffProbe: Codable, Equatable {
    var cliHandoffSupported = true
    var historyIndexAvailable = false
    var privateSession = false
    var lastHandoffSummary: String?
}

struct IntegrationProbe: Codable, Equatable {
    var uriScheme = UriSchemeProbe()
    var fileAssociations = FileAssociationProbe()
    var mediaControls = MediaControlsProbe()
    var fileReveal = FileRevealProbe()
    var browserBridge = BrowserBridgeProbe()
    var companionHandoff = CompanionHandoffProbe()
}

struct IntegrationStatusRow: Codable, Equatable {
    var id: IntegrationCapabilityId
    var title: String
    var value: String
    var detail: String
    var level: IntegrationStatusLevel
}

struct IntegrationStatusView: Codable, Equatable {
    var uriSchemeHandlingEnabled: Bool
    var rows: [IntegrationStatusRow]
    var diagnosticsText: String

    static let empty = IntegrationStatusView(
        uriSchemeHandlingEnabled: true,
        rows: [],
        diagnosticsText: "OK Player Integration Diagnostics"
    )
}
