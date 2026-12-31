import AppKit

/// A privacy change closes a paused file. libmpv can keep that pause across
/// stop/loadfile. Request Play once, then require a swap after the request.
struct BookmarkReopenCheck {
    enum Step: Equatable { case waiting, ready }

    let fixture: MediaSource
    let baseline: Int

    func step(_ snapshot: SessionSnapshot, swaps: Int, chapters: Int) -> Step {
        guard snapshot.source == fixture else { return .waiting }
        return snapshot.status == .playing && swaps > baseline && chapters == 2 ? .ready : .waiting
    }
}

@MainActor
extension VerifyRun {
    private var sidePanel: UpNextPanel { app.upNext.panel }
    private var chaptersPane: ChaptersPane { app.upNext.panel.chaptersPane }
    private var chapterlessClip: URL {
        options.fixture.deletingLastPathComponent().appendingPathComponent("02-chapterless.mp4")
    }

    func performChaptersStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .chaptersOpenPopulated:
            try await chaptersOpenPopulated()
        case .chaptersJumpAndArrows:
            try await chaptersJumpAndArrows()
        case .chaptersFolderPageKeys:
            try await chaptersFolderPageKeys()
        case .chaptersIntervalMarkers:
            try await chaptersIntervalMarkers()
        case .bookmarksAddRenameAndJump:
            try await bookmarksAddRenameAndJump()
        case .bookmarksReopenPrivateDeleteAndUnwritable:
            try await bookmarksReopenPrivateDeleteAndUnwritable()
        case .capture:
            guard let name = step.name, step.expect == .chaptersPanel else {
                throw VerifyError("Chapters capture lacks a name or chapters_panel expectation")
            }
            try await captureChapters(name)
        default:
            throw VerifyError("Unsupported chapters step \(step.action.rawValue)")
        }
    }

    private func positionStandardWindow() {
        if let area = app.window.screen?.visibleFrame {
            let width = min(1280, area.width)
            let height = min(800, area.height)
            app.window.setFrame(NSRect(x: area.midX - width / 2, y: area.midY - height / 2,
                                       width: width, height: height), display: true)
        }
    }

    // MARK: chapters-panel

    private func chaptersOpenPopulated() async throws {
        let before = swaps
        app.application(NSApp, open: [options.fixture])
        try await wait("chaptered fixture loaded with 3 chapters and 2-item folder playlist") {
            self.snapshot.source?.location == self.options.fixture.path &&
                self.snapshot.status == .playing && self.swaps > before &&
                self.chaptersPane.view.chapters.count == 3 &&
                !self.sidePanel.list.scanning && self.sidePanel.list.rows.count == 2
        }

        positionStandardWindow()
        app.osc.noteActivity()
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused before populated chapters capture") { self.snapshot.status == .paused }
        let seekSwaps = swaps
        try seek(1.5)
        try await wait("playhead inside chapter 0 at 1.5 s") {
            abs((self.snapshot.timePos ?? -1) - 1.5) <= 0.20 && self.swaps > seekSwaps &&
                self.chaptersPane.view.currentIndex == 0
        }

        app.upNext.button.performClick(nil)
        guard app.upNext.isShown, sidePanel.selectedTab == .chapters else {
            throw VerifyError("The OSC did not open the Chapters tab")
        }
        app.window.contentView?.layoutSubtreeIfNeeded()

        let titles = chaptersPane.view.chapters.map(\.title)
        if titles != ["Cold Open", "Main Titles", "The Confrontation"] ||
            chaptersPane.chaptersHeadingLabel.stringValue != "CHAPTERS · 3" ||
            chaptersPane.view.currentIndex != 0 ||
            !chaptersPane.chapterRows[0].row.isCurrent ||
            app.osc.previousButton.isEnabled ||
            !app.osc.nextButton.isEnabled ||
            app.osc.previousButton.toolTip != "Previous chapter" ||
            app.osc.nextButton.toolTip != "Next chapter" {
            failures.append("chapters_panel:initial_populated")
        }
    }

    /// #1016: a 95 s file without chapter metadata lists the session's interval
    /// markers (every 30 s, as on Linux) instead of the empty state; a click seeks.
    private func chaptersIntervalMarkers() async throws {
        let before = swaps
        app.application(NSApp, open: [options.fixture])
        try await wait("chapterless 95 s fixture playing") {
            self.snapshot.source?.location == self.options.fixture.path &&
                self.snapshot.status == .playing && self.swaps > before &&
                (self.snapshot.duration ?? 0) > 90
        }
        positionStandardWindow()
        app.osc.noteActivity()
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused before the markers check") { self.snapshot.status == .paused }
        app.upNext.button.performClick(nil)
        guard app.upNext.isShown else { throw VerifyError("The OSC did not open the side panel") }
        sidePanel.select(.chapters)
        app.window.contentView?.layoutSubtreeIfNeeded()

        let listed = try await waitUntil {
            self.chaptersPane.markerRows.map(\.titleLabel.stringValue) == ["Marker 1", "Marker 2", "Marker 3", "Marker 4"]
        }
        if !listed || chaptersPane.markersHeadingLabel.isHidden ||
            chaptersPane.markersHeadingLabel.stringValue != "INTERVAL MARKERS · 4" ||
            chaptersPane.markersCaptionLabel.stringValue != "Evenly spaced preview points for media without chapter metadata." ||
            chaptersPane.markerRows.map(\.timeLabel.stringValue) != ["00:00", "00:30", "01:00", "01:30"] ||
            !chaptersPane.emptyBox.isHidden || !chaptersPane.chapterRows.isEmpty ||
            app.osc.previousButton.isEnabled || app.osc.nextButton.isEnabled {
            failures.append("interval_markers:rows")
        }
        // #1024: the scrubber ticks every marker inside the media (not the one at 0), as on Linux.
        let expectedTicks = [30.0, 60.0, 90.0].map { $0 / (snapshot.duration ?? 1) }
        let ticks = app.osc.scrubber.markerTicks
        print("OKP_VERIFY interval marker ticks: \(ticks)")
        if ticks.count != expectedTicks.count || zip(ticks, expectedTicks).contains(where: { abs($0 - $1) > 0.002 }) ||
            !app.osc.scrubber.ticks.isEmpty {
            failures.append("interval_markers:ticks")
        }
        guard chaptersPane.markerRows.count == 4 else { return }
        chaptersPane.markerRows[2].activate()
        let jumped = try await waitUntil(timeout: 6) { abs((self.snapshot.timePos ?? -1) - 60) <= 0.6 }
        if !jumped { failures.append("interval_markers:jump") }
    }

    private func chaptersJumpAndArrows() async throws {
        // 1. Click chapter 2 row ("The Confrontation", 12.0 s).
        chaptersPane.chapterRows[2].activate()
        try await wait("chapter row click jumped to chapter 2") {
            self.chaptersPane.view.currentIndex == 2 &&
                (self.snapshot.timePos ?? -1) >= 11.7 &&
                self.app.osc.previousButton.isEnabled &&
                !self.app.osc.nextButton.isEnabled
        }

        // 2. Click primary OSC Previous chapter arrow -> should seek to chapter 1 (6.0 s).
        app.osc.previousButton.performClick(nil)
        let movedBack = try await waitUntil(timeout: options.control == "chapter_arrows_disabled" ? 0.8 : 6.0) {
            self.chaptersPane.view.currentIndex == 1 &&
                abs((self.snapshot.timePos ?? -1) - 6.0) <= 0.45 &&
                self.app.osc.previousButton.isEnabled &&
                self.app.osc.nextButton.isEnabled
        }
        if !movedBack {
            failures.append("chapters_panel:osc_chapter_arrows")
            return
        }

        // 3. Click primary OSC Next chapter arrow -> should seek back to chapter 2 (12.0 s).
        app.osc.nextButton.performClick(nil)
        let movedForward = try await waitUntil(timeout: 6.0) {
            self.chaptersPane.view.currentIndex == 2 &&
                abs((self.snapshot.timePos ?? -1) - 12.0) <= 0.45 &&
                self.app.osc.previousButton.isEnabled &&
                !self.app.osc.nextButton.isEnabled
        }
        if !movedForward {
            failures.append("chapters_panel:osc_chapter_arrows")
        }
    }

    private func chaptersFolderPageKeys() async throws {
        guard let video = app.video else { throw VerifyError("Video view unavailable") }
        _ = app.window.makeFirstResponder(video)

        // PageDown selects the next playlist item (02-chapterless.mp4).
        try pressKey("\u{F72D}", code: 121)
        try await wait("PageDown switched to chapterless clip") {
            self.snapshot.source?.location == self.chapterlessClip.path &&
                (self.snapshot.status == .playing || self.snapshot.status == .paused) &&
                self.chaptersPane.view.chapters.isEmpty
        }

        // PageUp returns to the previous playlist item (01-chaptered.mkv).
        try pressKey("\u{F72C}", code: 116)
        try await wait("PageUp returned to chaptered clip") {
            self.snapshot.source?.location == self.options.fixture.path &&
                (self.snapshot.status == .playing || self.snapshot.status == .paused) &&
                self.chaptersPane.view.chapters.count == 3
        }

        // PageDown again to inspect the honest empty Chapters state on the chapterless clip.
        try pressKey("\u{F72D}", code: 121)
        try await wait("PageDown returned to chapterless clip") {
            self.snapshot.source?.location == self.chapterlessClip.path &&
                (self.snapshot.status == .playing || self.snapshot.status == .paused) &&
                self.chaptersPane.view.chapters.isEmpty
        }
        if snapshot.status != .paused {
            _ = app.client?.dispatch(.setPaused(paused: true))
            try await wait("paused on chapterless clip") { self.snapshot.status == .paused }
        }
        let before = swaps
        try seek(1.5)
        try await wait("chapterless reference frame at 1.5 s") {
            abs((self.snapshot.timePos ?? -1) - 1.5) <= 0.25 && self.swaps > before
        }
        app.window.contentView?.layoutSubtreeIfNeeded()

        // The Linux empty state (#993): its copy, with Detect chapters above it.
        if !chaptersPane.view.chapters.isEmpty ||
            !chaptersPane.chapterRows.isEmpty ||
            chaptersPane.emptyBox.isHidden ||
            chaptersPane.emptyLabel.stringValue != "No chapters in this media yet." ||
            chaptersPane.detectionHeadingLabel.isHidden ||
            chaptersPane.detectionHeadingLabel.stringValue != "SCENE DETECTION" ||
            chaptersPane.detectionRow.isHidden || !chaptersPane.detectionRow.canDetect ||
            chaptersPane.detectionRow.titleLabel.stringValue != "Detect chapters" ||
            chaptersPane.detectionRow.subtitleLabel.stringValue != "Scan for scene changes in the background" ||
            chaptersPane.bookmarksHeadingLabel.stringValue != "BOOKMARKS · 0" ||
            chaptersPane.addBookmarkButton.isHidden ||
            app.osc.previousButton.isEnabled ||
            app.osc.nextButton.isEnabled {
            failures.append("chapters_panel:empty_state")
        }

        // Detect chapters resolves at once to the honest no-engine status, in its row and a
        // toast, without the bookmark error banner and without touching playback.
        let pausedAt = snapshot.timePos
        chaptersPane.detectionRow.activate()
        let resolved = try await waitUntil(timeout: 3) {
            self.chaptersPane.detectionRow.titleLabel.stringValue == "Scene detection isn't available yet" &&
                !self.chaptersPane.detectionRow.canDetect
        }
        if !resolved || !chaptersPane.errorBanner.isHidden || snapshot.status != .paused ||
            abs((snapshot.timePos ?? -1) - (pausedAt ?? -2)) > 0.25 ||
            chaptersPane.emptyLabel.stringValue != "No chapters in this media yet." {
            failures.append("chapters_panel:detect_chapters")
        }
    }

    // MARK: bookmarks

    private func bookmarksAddRenameAndJump() async throws {
        let before = swaps
        app.application(NSApp, open: [options.fixture])
        try await wait("bookmarks fixture loaded with 2 chapters") {
            self.snapshot.source?.location == self.options.fixture.path &&
                self.snapshot.status == .playing && self.swaps > before &&
                self.chaptersPane.view.chapters.count == 2
        }

        positionStandardWindow()
        app.osc.noteActivity()
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused before adding bookmark") { self.snapshot.status == .paused }
        let seekSwaps = swaps
        try seek(4.5)
        try await wait("playhead positioned at 4.5 s") {
            abs((self.snapshot.timePos ?? -1) - 4.5) <= 0.20 && self.swaps > seekSwaps
        }

        app.upNext.button.performClick(nil)
        guard app.upNext.isShown, sidePanel.selectedTab == .chapters else {
            throw VerifyError("The OSC did not open the Chapters tab for bookmarks")
        }

        // Add a bookmark at 4.5 s via the panel button.
        chaptersPane.addBookmarkButton.performClick(nil)
        try await wait("bookmark added with real decoded thumbnail") {
            self.chaptersPane.view.bookmarks.count == 1 &&
                self.chaptersPane.bookmarksHeadingLabel.stringValue == "BOOKMARKS · 1" &&
                self.chaptersPane.bookmarkRows.first?.hasDecodedThumbnail == true
        }

        // Rename the bookmark inline to "Key scene".
        guard let row = chaptersPane.bookmarkRows.first else {
            throw VerifyError("Bookmark row missing after add")
        }
        row.renameButton.performClick(nil)
        guard row.isEditing else {
            failures.append("bookmarks:inline_rename")
            return
        }
        row.renameField.stringValue = "Key scene"
        row.endEditing(commit: true)
        try await wait("renamed bookmark reflected in panel") {
            self.chaptersPane.view.bookmarks.first?.title == "Key scene" &&
                self.chaptersPane.bookmarkRows.first?.titleLabel.stringValue == "Key scene" &&
                self.chaptersPane.bookmarkRows.first?.hasDecodedThumbnail == true
        }

        // Move playhead into Chapter 1 (12.0 s) for the populated capture, then verify jump back.
        let awaySwaps = swaps
        try seek(12.0)
        try await wait("playhead moved to 12.0 s inside chapter 1") {
            abs((self.snapshot.timePos ?? -1) - 12.0) <= 0.25 && self.swaps > awaySwaps &&
                self.chaptersPane.view.currentIndex == 1
        }
        app.window.contentView?.layoutSubtreeIfNeeded()

        if app.osc.scrubber.bookmarkTicks.count != 1 {
            failures.append("bookmarks:timeline_tick")
        }
    }

    private func reopenBookmarksFixture() async throws {
        guard let client = app.client else { throw VerifyError("Missing bookmark session") }
        let fixture = MediaSource(kind: .local, location: options.fixture.path)
        let check = BookmarkReopenCheck(fixture: fixture, baseline: swaps)
        app.application(NSApp, open: [options.fixture])
        do {
            try await wait("reopened bookmarks fixture with a fresh video frame") {
                check.step(self.snapshot, swaps: self.swaps, chapters: self.chaptersPane.view.chapters.count) == .ready
            }
        } catch {
            throw VerifyError("\(error.localizedDescription). Fixture selected: \(snapshot.source == fixture), "
                + "status: \(snapshot.status.rawValue), new swaps: \(swaps - check.baseline), "
                + "chapters: \(chaptersPane.view.chapters.count), private: \(client.store.privateSession).")
        }

        positionStandardWindow()
        app.osc.noteActivity()
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused after reopen") { self.snapshot.status == .paused }
        app.upNext.button.performClick(nil)
        guard app.upNext.isShown, sidePanel.selectedTab == .chapters else {
            throw VerifyError("Chapters tab did not open after reopening the fixture")
        }
    }

    private func switchBookmarkPrivacy(enabled: Bool) async throws {
        // A local movie plays through the change, in both directions. Nothing is opened here.
        let fixture = MediaSource(kind: .local, location: options.fixture.path)
        let paused = swaps
        _ = app.client?.dispatch(.setPaused(paused: false))
        try await wait("bookmarks fixture plays before the privacy change") {
            self.snapshot.status == .playing && self.swaps > paused
        }
        guard let generation = app.osc.seekDetails?.sourceGeneration, let start = snapshot.timePos else {
            throw VerifyError("No playback clock before the privacy change")
        }
        let before = swaps
        guard app.commands.run("private-session") == .performed else {
            throw VerifyError("Could not toggle Private Session")
        }
        try await wait("the same movie plays on and Chapters shows the new privacy mode") {
            self.app.client?.store.privateSession == enabled && self.swaps > before &&
                self.chaptersPane.view.privateSession == enabled && self.chaptersPane.privacyBanner.isHidden != enabled
        }
        guard snapshot.source == fixture, snapshot.status == .playing, let now = snapshot.timePos,
              now >= start, now < start + 3, app.osc.seekDetails?.sourceGeneration == generation,
              app.upNext.isShown, sidePanel.selectedTab == .chapters, chaptersPane.view.chapters.count == 2 else {
            throw VerifyError("The privacy change interrupted the playing movie or its Chapters")
        }
        interactionChecks.append(["name": "bookmark-privacy-playback", "private": enabled, "start": start,
                                  "end": now, "generation": generation])
        _ = app.client?.dispatch(.setPaused(paused: true))
        try await wait("paused after the privacy change") { self.snapshot.status == .paused }
    }

    private func bookmarksReopenPrivateDeleteAndUnwritable() async throws {
        try await reopenBookmarksFixture()

        // 1. Verify named bookmark and thumbnail survived relaunch.
        let persisted = try await waitUntil(timeout: 6.0) {
            self.chaptersPane.view.bookmarks.count == 1 &&
                self.chaptersPane.view.bookmarks[0].title == "Key scene" &&
                abs(self.chaptersPane.view.bookmarks[0].time - 4.5) <= 0.35 &&
                self.chaptersPane.bookmarkRows.first?.hasDecodedThumbnail == true
        }
        if !persisted {
            failures.append("bookmarks:relaunch_persistence")
        }

        // 2. Seek away to 12.0 s, then click the bookmark row and verify jump back to saved time.
        try seek(12.0)
        try await wait("positioned at 12.0 s before bookmark jump") {
            abs((self.snapshot.timePos ?? -1) - 12.0) <= 0.30
        }
        let expectedTime = chaptersPane.view.bookmarks.first?.time ?? 4.5
        chaptersPane.bookmarkRows.first?.jump()
        let jumped = try await waitUntil(timeout: 6.0) {
            abs((self.snapshot.timePos ?? -1) - expectedTime) <= 0.30
        }
        if !jumped {
            failures.append("bookmarks:jump")
        }

        // 3. Repeat add and rename while Private Session is active.
        let saved = savedBookmarks()
        try await switchBookmarkPrivacy(enabled: true)
        // Bypass the guard only for the negative control's real button press.
        // The same movie stays open, so the write targets the same isolated fixture.
        let bypass = options.control == "bookmark_private_guard_disabled"
        if bypass { try await switchBookmarkPrivacy(enabled: false) }
        try seek(14.0)
        try await wait("positioned at 14.0 s for the bookmark privacy check") {
            self.chaptersPane.view.privateSession == !bypass && abs((self.snapshot.timePos ?? -1) - 14.0) <= 0.30
        }

        chaptersPane.addBookmarkButton.performClick(nil)
        guard let marks = historyBookmarkEntry()?["bookmarks"] as? [Double] else {
            throw VerifyError("Could not read saved bookmarks after Add")
        }
        if bypass {
            guard case .done = app.upNext.lastChaptersActionResult,
                  marks.count == 2, marks.contains(where: { abs($0 - 14.0) <= 0.30 }) else {
                throw VerifyError("Bookmark negative control did not persist the second mark")
            }
            try await switchBookmarkPrivacy(enabled: true)
        }
        _ = try await waitUntil(timeout: 0.6) { self.chaptersPane.view.bookmarks.count > 1 }
        let addedWhilePrivate = chaptersPane.view.bookmarks.count != 1 || marks.count != 1
        let suppressedAdd: Bool = {
            if case .suppressed = app.upNext.lastChaptersActionResult { return true }
            return false
        }()
        interactionChecks.append(["name": "bookmark-private-add", "saved_count": marks.count,
                                  "displayed_count": chaptersPane.view.bookmarks.count, "suppressed": suppressedAdd])
        if addedWhilePrivate || !suppressedAdd {
            failures.append("bookmarks:private_guard")
            // Clean up any stray mark created by the negative control so later steps stay isolated.
            for mark in chaptersPane.view.bookmarks where abs(mark.time - expectedTime) >= 0.5 {
                _ = app.client?.dispatch(.chapters(action: .removeBookmark(time: mark.time)))
            }
            app.upNext.refreshChapters()
        }

        // Rename while private must also be suppressed.
        chaptersPane.commitRename(at: expectedTime, title: "Private Rename")
        let suppressedRename: Bool = {
            if case .suppressed = app.upNext.lastChaptersActionResult { return true }
            return false
        }()
        if !suppressedRename || chaptersPane.view.bookmarks.first?.title != "Key scene" {
            failures.append("bookmarks:private_rename_guard")
        }

        try await switchBookmarkPrivacy(enabled: false)
        guard chaptersPane.view.bookmarks.count == 1, chaptersPane.view.bookmarks.first?.title == "Key scene",
              savedBookmarks() == saved else {
            throw VerifyError("Private Session changed the saved bookmark")
        }

        // The same buttons write again once the session is public.
        chaptersPane.addBookmarkButton.performClick(nil)
        try await wait("a bookmark is saved again after Private Session") {
            self.chaptersPane.view.bookmarks.count == 2 &&
                (self.historyBookmarkEntry()?["bookmarks"] as? [Double])?.count == 2
        }
        guard let added = chaptersPane.view.bookmarks.first(where: { abs($0.time - expectedTime) >= 0.5 }) else {
            throw VerifyError("The bookmark after Private Session has the wrong time")
        }
        chaptersPane.commitRename(at: added.time, title: "Public again")
        try await wait("a bookmark is renamed again after Private Session") {
            self.chaptersPane.view.bookmarks.contains { $0.title == "Public again" }
        }
        _ = app.client?.dispatch(.chapters(action: .removeBookmark(time: added.time)))
        app.upNext.refreshChapters()
        try await wait("only the first bookmark is left") { self.chaptersPane.view.bookmarks.count == 1 }

        // 4. Delete the bookmark and verify it persists empty to history.json.
        chaptersPane.bookmarkRows.first?.removeButton.performClick(nil)
        try await wait("bookmark removed from panel") {
            self.chaptersPane.view.bookmarks.isEmpty &&
                self.chaptersPane.bookmarksHeadingLabel.stringValue == "BOOKMARKS · 0"
        }
        if !historyBookmarksEmpty() {
            failures.append("bookmarks:delete_persistence")
        }

        // 5. Make data_dir unwritable and verify write failure is explicit and leaves 0 bookmarks.
        let dataDir = options.profile.appendingPathComponent("data", isDirectory: true)
        let savedError: Bool
        do {
            try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: dataDir.path)
            defer {
                try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: dataDir.path)
            }
            try seek(7.0)
            try await wait("positioned at 7.0 s for unwritable storage test") {
                abs((self.snapshot.timePos ?? -1) - 7.0) <= 0.30
            }
            chaptersPane.addBookmarkButton.performClick(nil)
            let failedAction: Bool = {
                if case .failed = app.upNext.lastChaptersActionResult { return true }
                return false
            }()
            savedError = failedAction && !chaptersPane.errorBanner.isHidden &&
                chaptersPane.view.bookmarks.isEmpty && historyBookmarksEmpty()
        }
        if !savedError {
            failures.append("bookmarks:unwritable_storage")
        }
        app.window.contentView?.layoutSubtreeIfNeeded()
    }

    private func historyBookmarkEntry() -> [String: Any]? {
        let historyPath = options.profile.appendingPathComponent("data/history.json")
        guard let data = try? Data(contentsOf: historyPath),
              let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let files = json["files"] as? [String: Any] else { return nil }
        return files[options.fixture.path] as? [String: Any]
    }

    private func savedBookmarks() -> NSDictionary {
        let entry = historyBookmarkEntry() ?? [:]
        return ["bookmarks": entry["bookmarks"] ?? [Any](), "bookmark_labels": entry["bookmark_labels"] ?? [Any]()]
    }

    private func historyBookmarksEmpty() -> Bool {
        guard let entry = historyBookmarkEntry() else { return false }
        let marks = (entry["bookmarks"] as? [Any]) ?? []
        let labels = (entry["bookmark_labels"] as? [Any]) ?? []
        return marks.isEmpty && labels.isEmpty
    }

    private func captureChapters(_ name: String) async throws {
        guard let root = app.window.contentView, let video = app.video else {
            throw VerifyError("The player window is unavailable", blocked: true)
        }
        _ = try await waitUntil(timeout: 3) {
            root.layoutSubtreeIfNeeded()
            let rect = self.sidePanel.convert(self.sidePanel.bounds, to: root)
            let bar = self.app.osc.panel.convert(self.app.osc.panel.bounds, to: root)
            return !self.sidePanel.isHidden && self.sidePanel.selectedTab == .chapters
                && abs(rect.maxX - root.bounds.maxX + 14) <= 0.5
                && abs(rect.minY - bar.maxY - 10) <= 0.5
                && abs(rect.width - min(352, root.bounds.width * 0.68)) <= 0.5 && rect.height > 0
        }
        root.layoutSubtreeIfNeeded()
        app.window.displayIfNeeded()
        let rect = sidePanel.convert(sidePanel.bounds, to: root)
        let bar = app.osc.panel.convert(app.osc.panel.bounds, to: root)
        let frameWidth = Int((video.bounds.width * 2).rounded())
        let frameHeight = Int((video.bounds.height * 2).rounded())
        guard let frame = try await captureVideoFrame(video, width: frameWidth, height: frameHeight) else {
            throw VerifyError("No decoded 2× video frame for chapters", blocked: true)
        }
        let width = Int((root.bounds.width * 2).rounded())
        let height = Int((root.bounds.height * 2).rounded())
        let compositor = await captureCompositor(width: width, height: height)
        guard let image = compositor ?? windowComposite(root: root, video: video, frame: frame.image),
              let bytes = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else {
            throw VerifyError("Cannot capture the chapters window", blocked: true)
        }
        let filename = name + ".png"
        try bytes.write(to: options.output.appendingPathComponent(filename))
        observations.append([
            "name": name, "png": filename, "render_scale": 2,
            "capture": compositor == nil ? "app_composite_2x" : "window_compositor_2x",
            "panel_bounds_points": dimensions(rect), "osc_rect_points": dimensions(bar),
            "chapters": chaptersPane.view.chapters.map(\.title),
            "current_chapter": chaptersPane.view.currentIndex as Any,
            "bookmarks": chaptersPane.view.bookmarks.map(\.title),
            "bookmark_thumbnails_loaded": chaptersPane.bookmarkRows.filter(\.hasDecodedThumbnail).count,
            "empty_message": chaptersPane.view.emptyMessage as Any,
            "detection": chaptersPane.view.detection?.title as Any,
            "error_banner": chaptersPane.errorBanner.isHidden ? "" : chaptersPane.errorBanner.text,
        ])
    }
}
