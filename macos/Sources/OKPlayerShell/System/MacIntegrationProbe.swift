import AppKit
import UniformTypeIdentifiers

/// Collects live macOS platform facts for Settings → Integration without ever
/// guessing default associations from `Info.plist` registration alone.
final class MacIntegrationProbe {
    static let browserHostName = "org.ok_player.browser"
    static let browserSearchDirEnv = "OKP_BROWSER_HOST_SEARCH_DIR"
    static let keyMediaTypes: [UTType] = [.mpeg4Movie, .quickTimeMovie, .mpeg4Audio, .mp3, .wav]

    struct BrowserCandidate {
        let name: String
        let hostsDirectory: URL
    }

    private let bundle: Bundle
    private let workspace: NSWorkspace
    private let fileManager: FileManager
    private let browserCandidatesOverride: [BrowserCandidate]?

    init(bundle: Bundle = .main,
         workspace: NSWorkspace = .shared,
         fileManager: FileManager = .default,
         browserCandidates: [BrowserCandidate]? = nil) {
        self.bundle = bundle
        self.workspace = workspace
        self.fileManager = fileManager
        self.browserCandidatesOverride = browserCandidates
    }

    func collect(system: SystemIntegration?,
                 systemStarted: Bool,
                 mediaControlsHostNote: String? = nil) -> IntegrationProbe {
        let info = bundle.infoDictionary ?? [:]
        return IntegrationProbe(
            uriScheme: probeUriScheme(info: info),
            fileAssociations: probeFileAssociations(info: info),
            mediaControls: MediaControlsProbe(
                nowPlayingActive: systemStarted && system != nil,
                remoteCommandsRegistered: systemStarted && (system?.isRemoteCommandsActive ?? false),
                dockMenuAvailable: system != nil,
                displaySleepAvailable: system != nil,
                hostPrivilegeNote: mediaControlsHostNote
            ),
            fileReveal: FileRevealProbe(
                supported: true,
                activeSourceRevealable: false // Filled authoritatively by Rust session.
            ),
            browserBridge: probeBrowserBridge(),
            companionHandoff: CompanionHandoffProbe(
                cliHandoffSupported: true,
                historyIndexAvailable: false, // Filled authoritatively by Rust session.
                privateSession: false, // Filled authoritatively by Rust session.
                lastHandoffSummary: nil
            )
        )
    }

    func probeUriScheme(info: [String: Any]) -> UriSchemeProbe {
        let registered = Self.declaresUrlScheme("ok-player", in: info)
        var defaultMatches: Bool?
        if let probeURL = URL(string: "ok-player://open") {
            if let handlerURL = workspace.urlForApplication(toOpen: probeURL) {
                defaultMatches = matchesCurrentBundle(handlerURL)
            } else {
                defaultMatches = false
            }
        }
        return UriSchemeProbe(
            bundleRegistered: registered,
            handlingEnabled: true, // Overridden authoritatively by Rust session.
            defaultHandlerMatches: defaultMatches
        )
    }

    func probeFileAssociations(info: [String: Any]) -> FileAssociationProbe {
        let claims = DocumentTypeCheck.claims(info)
        var defaultCount: UInt32 = 0
        var checked: UInt32 = 0
        for type in Self.keyMediaTypes {
            checked += 1
            if let handler = workspace.urlForApplication(toOpen: type), matchesCurrentBundle(handler) {
                defaultCount += 1
            }
        }
        return FileAssociationProbe(
            declaredVideoTypes: UInt32(claims.video.count),
            declaredAudioTypes: UInt32(claims.audio.count),
            declaredPlaylistTypes: UInt32(claims.playlist.count),
            declaredFolderType: !claims.folder.isEmpty,
            defaultKeyTypes: defaultCount,
            checkedKeyTypes: checked
        )
    }

    func probeBrowserBridge() -> BrowserBridgeProbe {
        let candidates = browserCandidatesOverride ?? defaultBrowserCandidates()
        var probe = BrowserBridgeProbe()
        var problems: [String] = []

        for candidate in candidates {
            let manifestURL = candidate.hostsDirectory.appendingPathComponent("\(Self.browserHostName).json")
            guard fileManager.fileExists(atPath: manifestURL.path) else { continue }
            probe.nativeHostInstalled = true

            guard let data = try? Data(contentsOf: manifestURL),
                  data.count <= 64 * 1024,
                  let doc = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                problems.append("\(candidate.name): manifest is unreadable or invalid JSON")
                continue
            }
            let nameOk = (doc["name"] as? String) == Self.browserHostName
            let typeOk = (doc["type"] as? String) == "stdio"
            guard nameOk, typeOk, let hostPath = doc["path"] as? String, hostPath.hasPrefix("/") else {
                problems.append("\(candidate.name): manifest fields are invalid")
                continue
            }
            guard isExecutableFile(atPath: hostPath) else {
                problems.append("\(candidate.name): native host helper is missing or not executable")
                continue
            }
            probe.nativeHostExecutable = true

            let configURL = URL(fileURLWithPath: hostPath)
                .deletingLastPathComponent()
                .appendingPathComponent("host-config.json")
            guard let cfgData = try? Data(contentsOf: configURL),
                  cfgData.count <= 16 * 1024,
                  let cfgDoc = try? JSONSerialization.jsonObject(with: cfgData) as? [String: Any],
                  let playerPath = cfgDoc["player_path"] as? String,
                  playerPath.hasPrefix("/"),
                  isExecutableFile(atPath: playerPath) else {
                problems.append("\(candidate.name): configured OK Player launcher is missing or not executable")
                continue
            }
            probe.playerPathValid = true
            if !probe.configuredBrowsers.contains(candidate.name) {
                probe.configuredBrowsers.append(candidate.name)
            }
        }

        if !probe.playerPathValid && !problems.isEmpty {
            probe.detailNote = problems.joined(separator: "; ")
        }
        return probe
    }

    static func declaresUrlScheme(_ scheme: String, in info: [String: Any]) -> Bool {
        let entries = info["CFBundleURLTypes"] as? [[String: Any]] ?? []
        return entries.contains { entry in
            let schemes = entry["CFBundleURLSchemes"] as? [String] ?? []
            return schemes.contains { $0.caseInsensitiveCompare(scheme) == .orderedSame }
        }
    }

    private func matchesCurrentBundle(_ handlerURL: URL) -> Bool {
        let currentURL = bundle.bundleURL.standardizedFileURL.resolvingSymlinksInPath()
        let candidateURL = handlerURL.standardizedFileURL.resolvingSymlinksInPath()
        if candidateURL == currentURL { return true }
        if let expectedID = bundle.bundleIdentifier,
           let candidateID = Bundle(url: candidateURL)?.bundleIdentifier {
            return expectedID == candidateID
        }
        return false
    }

    private func isExecutableFile(atPath path: String) -> Bool {
        var isDir: ObjCBool = false
        guard fileManager.fileExists(atPath: path, isDirectory: &isDir), !isDir.boolValue else {
            return false
        }
        return fileManager.isExecutableFile(atPath: path)
    }

    private func defaultBrowserCandidates() -> [BrowserCandidate] {
        if let override = ProcessInfo.processInfo.environment[Self.browserSearchDirEnv], !override.isEmpty {
            return [BrowserCandidate(name: "Chromium", hostsDirectory: URL(fileURLWithPath: override, isDirectory: true))]
        }
        let appSupport = fileManager.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Library/Application Support", isDirectory: true)
        let definitions: [(String, String)] = [
            ("Helium", "Helium/NativeMessagingHosts"),
            ("Google Chrome", "Google/Chrome/NativeMessagingHosts"),
            ("Chromium", "Chromium/NativeMessagingHosts"),
            ("Brave", "BraveSoftware/Brave-Browser/NativeMessagingHosts"),
            ("Microsoft Edge", "Microsoft Edge/NativeMessagingHosts"),
            ("Vivaldi", "Vivaldi/NativeMessagingHosts"),
            ("Arc", "Arc/User Data/NativeMessagingHosts"),
        ]
        return definitions.map { name, relative in
            BrowserCandidate(name: name, hostsDirectory: appSupport.appendingPathComponent(relative, isDirectory: true))
        }
    }
}
