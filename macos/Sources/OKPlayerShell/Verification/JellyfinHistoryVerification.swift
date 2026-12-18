import AppKit

/// Keep verification logs independent of addresses, credentials and profile
/// data, even if a future client returns a server-provided error message.
enum JellyfinHistoryDiagnostic {
    static func code(for problem: String?) -> String {
        guard let problem else { return "none" }
        switch problem {
        case "Check the Jellyfin request and try again.": return "request"
        case "Could not reach Jellyfin. Check the address, connection and TLS certificate.": return "transport"
        case "Jellyfin returned an unexpected response. Check the server address.": return "response"
        case "Jellyfin did not offer a compatible original for Direct Play.": return "edition"
        case "The server did not return the requested media bytes. Direct Play requires HTTP range support.":
            return "range"
        case "Sign in to Jellyfin again.": return "expired"
        case "This Jellyfin account cannot access that resource.": return "denied"
        case "Too many Jellyfin requests. Wait a moment and try again.": return "throttled"
        case "Could not save this profile’s Jellyfin history or preference.": return "store"
        case "Could not read the library response.": return "bridge"
        case "Could not open the original file from Jellyfin.": return "stream"
        default: return "other"
        }
    }
}

@MainActor
extension VerifyRun {
    /// Network writes are restricted to the disposable synthetic loopback
    /// instance launched by verify-jellyfin-history.py. Never import a login.
    func verifyJellyfinHistory(_ window: NSWindow) async throws {
        guard options.permitsUnifiedChecks, options.scenarioID == "jellyfin-history",
              let raw = ProcessInfo.processInfo.environment["OKP_VERIFY_JELLYFIN_PORT"],
              let port = UInt16(raw), port > 0, let client = app.client,
              app.history.welcome.entries.isEmpty, !client.store.privateSession else {
            throw VerifyError("Requires an isolated preview, a fresh profile and the loopback fixture")
        }
        let library = app.jellyfinLibrary
        window.setContentSize(CGSize(width: 990, height: 660))
        func capture(_ name: String) async throws {
            try await Task.sleep(nanoseconds: 280_000_000)
            let mode = try await captureUtilityImage(window, name: name)
            observations.append(["name": name, "capture": mode])
        }
        app.browse(.library)
        library.server = "http://127.0.0.1:\(port)"
        library.username = "Viewer"
        library.connect(password: "fixture")
        try await wait("authenticated dated viewing from the loopback account") {
            library.viewingWritable && library.viewingHistory.first?.title == "Midnight"
        }
        guard let remote = library.viewingHistory.first, remote.lastPlayed == 1_767_225_600,
              remote.device == nil, remote.position == 8, !library.syncEnabled else {
            throw VerifyError("Expected the actual server date and position with no invented device")
        }
        app.browse(.home)
        try await wait("Jellyfin reached Continue") { self.app.history.welcome.entries.first?.remoteId != nil }
        try await capture("jellyfin-continue")
        let entry = app.history.welcome.entries[0]
        app.history.welcome.resume(entry)
        try await wait("the stream starts at the remote position") {
            self.snapshot.status == .playing && self.snapshot.source?.isJellyfinStream == true &&
                (self.snapshot.timePos ?? 0) > 8.5 && self.swaps > 1
        }
        let clock = snapshot.timePos ?? 0
        let swapsAtOpen = swaps
        app.browse(.history)
        try await wait("History and continuing Direct Play share the window") {
            guard case .sections(let rows) = self.app.history.page.content else { return false }
            return rows.flatMap(\.entries).contains { $0.remoteId == entry.remoteId } &&
                self.app.navigation.inCorner && self.swaps > swapsAtOpen + 2 &&
                (self.snapshot.timePos ?? 0) > clock + 0.5
        }
        try await captureMovieSurface(window, "jellyfin-history")
        app.closeMedia()
        try await wait("closing records a Mac point in the signed-in profile") {
            self.snapshot.source == nil && library.viewingHistory.first?.device == "Mac" &&
                (library.viewingHistory.first?.position ?? 0) > 8
        }
        let config = options.profile.appendingPathComponent("config")
        let files = try FileManager.default.contentsOfDirectory(at: config, includingPropertiesForKeys: nil)
        guard let file = files.first(where: { $0.lastPathComponent.hasPrefix("jellyfin-viewing-v1-") }) else {
            throw VerifyError("No profile-bound viewing file")
        }
        let saved = try Data(contentsOf: file)
        app.history.page.setPrivate(true)
        try await wait("guest surfaces contain no previous viewing") {
            client.store.privateSession && library.privateSession && library.historyCandidates.isEmpty &&
                self.app.history.welcome.entries.isEmpty && !library.applyingVisibility
        }
        try await capture("jellyfin-guest")
        app.browse(.library)
        try await wait("guest can browse the catalogue") { library.items.first?.title == "Midnight" }
        guard let guest = library.items.first, guest.position == 0, guest.progress == 0,
              guest.lastPlayed == nil, guest.played == nil, !library.canChangeSync else {
            throw VerifyError("The guest library retained profile data")
        }
        window.setContentSize(CGSize(width: 490, height: 600))
        try await capture("jellyfin-guest-library")
        library.selection = guest
        library.play(guest) { [weak self] source, start in self?.app.play(source, resumeFrom: start) }
        try await wait("guest playback starts at the beginning") {
            self.snapshot.source?.isJellyfinStream == true && self.snapshot.status == .playing &&
                (self.snapshot.timePos ?? 9) < 3
        }
        app.closeMedia()
        try await wait("guest playback closed") { self.snapshot.source == nil }
        guard try Data(contentsOf: file) == saved else { throw VerifyError("Guest changed the profile document") }
        app.history.page.setPrivate(false)
        try await wait("restored profile, still no consent") {
            !client.store.privateSession && library.canChangeSync && !library.syncEnabled &&
                library.viewingHistory.first?.device == "Mac"
        }
        let previous = library.viewingHistory[0].position
        library.setSyncEnabled(true, for: library.consentEpoch)
        try await wait("explicit consent registered on this profile") { library.syncEnabled }
        app.browse(.home)
        try await wait("saved Mac point is offered") {
            self.app.history.welcome.entries.first?.resumeFrom == previous
        }
        app.history.welcome.resume(app.history.welcome.entries[0])
        try await wait("the same edition resumes at the local point") {
            self.snapshot.status == .playing && self.snapshot.source?.isJellyfinStream == true &&
                (self.snapshot.timePos ?? 0) > previous + 1
        }
        app.closeMedia()
        try await wait("final sample saved and server response received") {
            self.snapshot.source == nil && (library.viewingHistory.first?.position ?? 0) > previous
        }
        library.setSyncEnabled(false, for: library.consentEpoch)
        try await wait("consent withdrawn before testing local EOF") {
            !library.changingConsent && !library.syncEnabled && library.problem == nil
        }
        app.browse(.library)
        library.show(.movies)
        try await wait("the fixture has distinct years") {
            !library.loading && library.years == [2026, 2025, 2023]
        }
        library.selectYear(2025)
        try await wait("only Midnight matches the year") {
            !library.loading && library.items.map(\.id) == [remote.id] && library.items.first?.played != true
        }
        let film = library.items[0]
        library.selection = film
        try await wait("the filtered movie page has loaded its Direct Play edition") {
            library.selection == film && library.details != nil && library.chosen != nil &&
                !library.busy && !library.multipleSources
        }
        var delivered = false
        let before = swaps
        let edition = library.chosen
        let audio = library.audioIndex != nil
        let subtitle = library.subtitleIndex != nil
        let started = ProcessInfo.processInfo.systemUptime
        library.play(film) { [weak self] source, start in
            delivered = true
            self?.app.play(source, resumeFrom: start)
        }
        let submitted = library.busy || delivered
        do {
            // A rejected Play refreshes the details without retrying. Report
            // the rejection immediately, before waiting for decoder frames.
            try await wait("the filtered Direct Play request finished") { delivered || !library.busy }
            guard delivered else {
                let code = JellyfinHistoryDiagnostic.code(for: library.problem)
                throw VerifyError("Filtered Direct Play failed before handoff (\(code))")
            }
            let remaining = 10 - (ProcessInfo.processInfo.systemUptime - started)
            try await wait("the filtered movie plays through a new Direct Play reader", timeout: remaining) {
                self.snapshot.status == .playing && self.snapshot.source?.isJellyfinStream == true &&
                    self.swaps > before + 2 && (self.snapshot.duration ?? 0) >= 24
            }
        } catch {
            print("OKP_VERIFY submitted=\(submitted) delivered=\(delivered) busy=\(library.busy)",
                  "failedPlay=\(library.failedPlay == film.id) error=\(JellyfinHistoryDiagnostic.code(for: library.problem))",
                  "viewing=\(JellyfinHistoryDiagnostic.code(for: library.viewingProblem))",
                  "selected=\(library.selection == film) pinned=\(edition?.revision != nil)",
                  "sameEdition=\(library.chosen?.id == edition?.id) sameRevision=\(library.chosen?.revision == edition?.revision)",
                  "audio=\(audio) subtitle=\(subtitle) choices=\(library.versions.count)",
                  "elapsedMs=\(Int((ProcessInfo.processInfo.systemUptime - started) * 1000))",
                  "status=\(snapshot.status) stream=\(snapshot.source?.isJellyfinStream == true)",
                  "swaps=\(swaps - before) duration=\(snapshot.duration ?? 0)")
            fflush(stdout)
            throw error
        }
        guard let duration = snapshot.duration else { throw VerifyError("No Jellyfin duration") }
        _ = client.dispatch(.seek(seconds: duration - 1.2, mode: .absolute, precision: .exact))
        try await wait("natural EOF returns to the same filtered movie with a local watched mark") {
            self.snapshot.source == nil && self.app.navigation.section == .library &&
                !self.app.browser.chrome.local && library.shelf == .movies && library.year == 2025 &&
                library.selection == nil && library.items.map(\.id) == [remote.id] &&
                library.items.first?.played == true && library.viewingHistory.first?.played == true &&
                library.viewingHistory.first?.device == "Mac" && !library.syncEnabled
        }
        try await capture("jellyfin-year-eof")
        library.signOut()
        guard library.historyCandidates.isEmpty, library.queued.isEmpty, !library.syncEnabled else {
            throw VerifyError("The signed-out profile left data on screen")
        }
        interactionChecks.append(["name": "verified-jellyfin-viewing", "remote_seconds": 8,
                                  "local_seconds": previous, "guest_document_unchanged": true,
                                  "watched_after_eof": true, "filtered_year": 2025])
    }
}
