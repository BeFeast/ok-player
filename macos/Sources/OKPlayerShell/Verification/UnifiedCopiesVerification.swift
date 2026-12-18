import AppKit

@MainActor
extension VerifyRun {
    /// The loopback fixture records the two complete reads and rejects any
    /// progress write before both comparisons and both UserData checks.
    func verifyUnifiedCopies(_ window: NSWindow) async throws {
        let files = FileManager.default
        let library = app.jellyfinLibrary
        let history = options.profile.appendingPathComponent("data/history.json")
        guard options.permitsUnifiedChecks, options.scenarioID == "unified-copies",
              options.fixture.lastPathComponent == "Midnight.mp4",
              let raw = ProcessInfo.processInfo.environment["OKP_VERIFY_JELLYFIN_PORT"],
              let port = UInt16(raw), port > 0, let client = app.client, !client.store.privateSession,
              app.history.welcome.entries.isEmpty, library.user == nil, snapshot.source == nil,
              !files.fileExists(atPath: history.path) else {
            throw VerifyError("Requires an isolated preview, a fresh profile and the synthetic loopback fixture")
        }
        let root = options.profile.resolvingSymlinksInPath().appendingPathComponent(UUID().uuidString, isDirectory: true)
        try files.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? files.removeItem(at: root) }
        let original = root.appendingPathComponent("Original.mp4")
        let different = root.appendingPathComponent("Different.mp4")
        try files.copyItem(at: options.fixture.resolvingSymlinksInPath(), to: original)
        try files.copyItem(at: original, to: different)
        do {
            let file = try FileHandle(forUpdating: different)
            defer { try? file.close() }
            let size = try file.seekToEnd()
            try file.seek(toOffset: size / 3)
            guard let byte = try file.read(upToCount: 1)?.first else { throw VerifyError("Empty comparison fixture") }
            try file.seek(toOffset: size / 3)
            try file.write(contentsOf: Data([byte ^ 1]))
            guard try file.seekToEnd() == size else { throw VerifyError("Changing one byte changed the fixture size") }
        }

        window.setContentSize(CGSize(width: 990, height: 660))
        app.browse(.library)
        library.server = "http://127.0.0.1:\(port)"
        library.username = "Viewer"
        library.connect(password: "fixture")
        try await wait("the isolated account has one resumable movie") {
            library.canChangeSync && library.viewingHistory.first?.title == "Midnight" && !library.loading
        }
        guard let remote = library.viewingHistory.first, remote.position == 8, !library.syncEnabled else {
            throw VerifyError("Expected an eight-second remote point and no prior consent")
        }
        library.setSyncEnabled(true, for: library.consentEpoch)
        try await wait("profile consent saved") { library.syncEnabled }
        library.selectViewing(remote)
        try await wait("a single edition with a revision is selected") {
            library.chosen?.revision != nil && library.details != nil && !library.multipleSources && !library.busy
        }

        var acceptedMismatch = false
        library.verifyLocal(different, for: remote, report: true) { _, _ in acceptedMismatch = true }
        try await wait("the same-size comparison finishes") { library.comparisonProgress == nil }
        guard !acceptedMismatch, snapshot.source == nil, library.viewingHistory.first?.position == 8,
              library.historyCandidates.flatMap(\.equivalentPaths).isEmpty,
              library.comparisonProblem == "The files differ. Each version keeps its own position." else {
            throw VerifyError("A different copy was accepted or comparison failed for an unrelated reason")
        }
        try await Task.sleep(nanoseconds: 280_000_000)
        let mode = try await captureUtilityImage(window, name: "copies-mismatch")
        observations.append(["name": "copies-mismatch", "capture": mode])

        let before = swaps
        let expected = MediaSource(kind: .local, location: original.path)
        var resumed = false
        library.verifyLocal(original, for: remote, report: true) { [weak self] source, start in
            guard source == expected, start == remote.position else { return }
            resumed = true
            self?.app.play(source, resumeFrom: start)
        }
        try await wait("the identical copy is fully compared") { library.comparisonProgress == nil }
        guard resumed, library.comparisonProblem == nil else {
            throw VerifyError("The verified copy did not receive the remote position")
        }
        try await wait("local playback advances from the eight-second server position", timeout: 7) {
            self.snapshot.source == expected && self.snapshot.status == .playing && self.app.video?.hasVideo == true &&
                self.swaps > before + 2 && (self.snapshot.timePos ?? 0) > 9
        }
        try await captureMovieSurface(window, "copies-local-playback")
        let frames = swaps - before
        app.closeMedia()
        try await wait("the Mac point belongs only to the verified file") {
            self.snapshot.source == nil && library.viewingHistory.first?.device == "Mac" &&
                (library.viewingHistory.first?.position ?? 0) > 8 &&
                library.historyCandidates.flatMap(\.equivalentPaths) == [original.path]
        }
        let saved = library.viewingHistory[0].position
        library.setSyncEnabled(false, for: library.consentEpoch)
        try await wait("profile consent withdrawn") { !library.changingConsent && !library.syncEnabled }
        library.signOut()
        guard library.historyCandidates.isEmpty, !library.syncEnabled else {
            throw VerifyError("The verified copy outlived the signed-in profile")
        }
        interactionChecks.append(["name": "verified-local-copy", "mismatched_bytes_refused": true,
                                  "matching_copy_started_locally": true, "resume_seconds": remote.position,
                                  "saved_seconds": saved, "frame_swaps": frames])
    }
}
