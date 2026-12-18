import Darwin
import Foundation
import Security

extension VerificationOptions {
    private static let localChecks: Set<String> = [
        "unified-history", "unified-shelf", "unified-folders", "unified-queue", "unified-finder",
    ]
    private static let serverChecks: Set<String> = [
        "jellyfin-history", "unified-copies", "unified-series", "unified-libraries", "unified-jellyfin-tools",
    ]

    // Validate once, before opening a session. An invalid invocation must never
    // fall through to an ordinary launch, including the launch-time Finder event.
    static let launch: VerificationOptions? = {
        guard let options = VerificationOptions(arguments: CommandLine.arguments) else { return nil }
        if localChecks.contains(options.scenarioID) || serverChecks.contains(options.scenarioID) {
            guard options.permitsUnifiedChecks else { return nil }
        }
        return options
    }()

    var permitsUnifiedChecks: Bool { SessionConfig.isPreview || hostedUnified }

    func validateUnifiedZIP(source: String) -> Bool {
        let app = Bundle.main
        guard let info = app.infoDictionary, let executable = app.executableURL,
              let temporary = Self.userTemporaryDirectory,
              validUnifiedLayout(source: source, info: info, bundle: app.bundleURL, executable: executable,
                                 temporary: temporary, environment: ProcessInfo.processInfo.environment) else {
            fputs("Verification requires the relocated ZIP and a new isolated scenario directory.\n", stderr)
            return false
        }
        // Both ad hoc and self-signed CI packages must have valid code under
        // the app identifier and pass the same nested verification as the ZIP.
        let flags = SecCSFlags(rawValue: 0)
        var running: SecCode?
        var requirement: SecRequirement?
        guard SecCodeCopySelf(flags, &running) == errSecSuccess, let running,
              SecRequirementCreateWithString("identifier \"uk.oklabs.ok-player\"" as CFString,
                                             flags, &requirement) == errSecSuccess, let requirement,
              SecCodeCheckValidity(running, flags, requirement) == errSecSuccess else {
            fputs("Running code failed the OK Player signature requirement.\n", stderr)
            return false
        }
        let check = Process()
        check.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
        check.arguments = ["--verify", "--deep", "--strict", app.bundlePath]
        do { try check.run() } catch { return false }
        check.waitUntilExit()
        return check.terminationReason == .exit && check.terminationStatus == 0
    }

    // TMPDIR alone is caller-controlled. Use the system's per-user directory.
    static var userTemporaryDirectory: URL? {
        var path = [CChar](repeating: 0, count: Int(PATH_MAX))
        let length = confstr(Int32(_CS_DARWIN_USER_TEMP_DIR), &path, Int(PATH_MAX))
        guard length > 1, length <= path.count else { return nil }
        return URL(fileURLWithPath: String(cString: path), isDirectory: true).resolvingSymlinksInPath()
    }

    func validUnifiedLayout(source: String, info: [String: Any], bundle: URL, executable: URL,
                            temporary: URL, environment: [String: String]) -> Bool {
        let server = Self.serverChecks.contains(scenarioID)
        guard server || Self.localChecks.contains(scenarioID),
              appearance == "light" || appearance == "dark",
              source.utf8.count == 40, source.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }),
              info["OKPSourceSHA"] as? String == source, info["OKPPackageKind"] as? String == "ZIP preview",
              info["CFBundleIdentifier"] as? String == "uk.oklabs.ok-player",
              info["CFBundleExecutable"] as? String == "ok-player",
              let signing = info["OKPUpdateSigningMode"] as? String, ["ad-hoc", "self-signed"].contains(signing)
        else { return false }
        let port = environment["OKP_VERIFY_JELLYFIN_PORT"]
        if server {
            guard let port, let number = UInt16(port), number > 0 else { return false }
        } else if port != nil { return false }

        let files = FileManager.default
        func privateDirectory(_ url: URL) -> Bool {
            guard let attributes = try? files.attributesOfItem(atPath: url.path) else { return false }
            return attributes[.type] as? FileAttributeType == .typeDirectory &&
                (attributes[.ownerAccountID] as? NSNumber)?.uint32Value == getuid() &&
                (attributes[.posixPermissions] as? NSNumber)?.intValue == 0o700
        }
        func regular(_ url: URL) -> Bool {
            guard let attributes = try? files.attributesOfItem(atPath: url.path) else { return false }
            return attributes[.type] as? FileAttributeType == .typeRegular
        }
        let run = profile.deletingLastPathComponent()
        let work = run.deletingLastPathComponent()
        let home = run.appendingPathComponent("home")
        let media = run.appendingPathComponent("media")
        let movie = server ? "Midnight.mp4" : "movie.mov"
        // Compare resolved system paths (the system temp URL can start with
        // either /var or /private/var). Check each child itself, without
        // following a symbolic link in the private directory hierarchy.
        let expectedApp = work.resolvingSymlinksInPath().appendingPathComponent("relocated/OK Player.app")
        guard work.lastPathComponent.hasPrefix("okp-verify-"),
              work.deletingLastPathComponent().resolvingSymlinksInPath().path == temporary.path,
              run.lastPathComponent == appearance,
              [work, run, home, profile, media, output].allSatisfy(privateDirectory),
              bundle.resolvingSymlinksInPath().path == expectedApp.path,
              executable.resolvingSymlinksInPath().path == expectedApp.appendingPathComponent("Contents/MacOS/ok-player").path,
              environment["HOME"] == home.path, environment["CFFIXED_USER_HOME"] == home.path,
              environment["TMPDIR"] == work.deletingLastPathComponent().path,
              profile.lastPathComponent == "profile", output.path == run.appendingPathComponent("evidence").path,
              (try? files.contentsOfDirectory(atPath: output.path)) == [],
              fixture.path == media.appendingPathComponent(movie).path, regular(fixture),
              (try? files.contentsOfDirectory(atPath: media.path)) == [movie],
              scenario.path == run.appendingPathComponent(scenarioID + ".json").path, regular(scenario),
              let spec = try? readScenario(), spec.id == scenarioID, spec.schemaVersion == 1,
              spec.steps.count == 1, spec.steps.first?.action == .open, spec.steps.first?.phase == nil,
              let entries = try? files.contentsOfDirectory(atPath: profile.path)
        else { return false }
        if scenarioID != "unified-shelf" { return entries.isEmpty }
        // This one case starts with a synthetic legacy shelf. No saved settings,
        // credentials, additional history or links to another profile may enter.
        let data = profile.appendingPathComponent("data")
        let samples = profile.appendingPathComponent("samples")
        guard Set(entries) == ["data", "samples"], privateDirectory(data), privateDirectory(samples),
              (try? files.contentsOfDirectory(atPath: data.path)) == ["history.json"],
              regular(data.appendingPathComponent("history.json")),
              let clips = try? files.contentsOfDirectory(atPath: samples.path), clips.count == 20
        else { return false }
        return clips.allSatisfy { regular(samples.appendingPathComponent($0)) }
    }
}
