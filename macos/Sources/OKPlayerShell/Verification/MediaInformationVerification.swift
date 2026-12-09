import AppKit

@MainActor
extension VerifyRun {
    func performMediaInformationStep(_ step: VerificationScenario.Step) async throws {
        if step.action == .mediaInformationOpen {
            try await verifyMediaInformationOpen()
            return
        }
        guard let panel = app.mediaInformationPanel, panel.isVisible else {
            throw VerifyError("Media Information utility is unavailable")
        }
        switch step.action {
        case .mediaInformationTab:
            guard let tab = mediaInformationTab(step.expect), let action = panel.tabs.action else {
                throw VerifyError("Missing Media Information tab")
            }
            panel.tabs.selectedSegment = tab.rawValue
            let changed = NSApp.sendAction(action, to: panel.tabs.target, from: panel.tabs)
            checkMediaInformation(changed && panel.selectedTab == tab, "select_tab")
            if tab == .stats {
                let before = mediaInformationRow(panel.presentation?.information?.stats, "Position")
                let changed = try await waitUntil {
                    let next = self.mediaInformationRow(panel.presentation?.information?.stats, "Position")
                    return next != nil && next != before
                }
                checkMediaInformation(changed, "live_statistics")
            }
        case .mediaInformationResize:
            let before = panel.frame
            panel.setContentSize(panel.contentMinSize)
            panel.setFrameOrigin(NSPoint(x: before.minX + 18, y: before.minY + 18))
            panel.contentView?.layoutSubtreeIfNeeded()
            checkMediaInformation(panel.styleMask.contains(.resizable) && panel.isMovable
                                  && panel.contentView?.bounds.size == panel.contentMinSize
                                  && panel.frame.origin != before.origin && panel.copyButton.isEnabled,
                                  "move_resize")
        case .mediaInformationCopy:
            try await wait("Media Information published copyable diagnostics") {
                panel.copyButton.isEnabled && panel.presentation?.information != nil
            }
            guard let action = panel.copyButton.action else { throw VerifyError("Missing Copy All action") }
            let pasteboard = NSPasteboard.general
            let prior = pasteboard.changeCount
            // Dispatch the same action synchronously. performClick can spin the
            // run loop for its highlight, letting the live statistics refresh
            // between the copy action and our read of the published text.
            let sent = NSApp.sendAction(action, to: panel.copyButton.target, from: panel.copyButton)
            let copied = pasteboard.string(forType: .string)
            let identity = MediaInfoSheet.clipboardIdentity()
            checkMediaInformation(sent && pasteboard.changeCount != prior
                                  && copied == panel.presentation?.information?.clipboardText
                                  && copied?.contains("Matroska") == true
                                  && copied?.contains("Resolution: 640 x 360") == true,
                                  "copied_sheet")
            // As on Linux (#993): the header names the build and platform, and the path
            // and the file's tags are copied too.
            checkMediaInformation(copied?.hasPrefix("OK Player Media Information\nApp: OK Player "
                                                    + "\(identity.appBuild)\nPlatform: macOS / libmpv\n") == true
                                  && copied?.contains("Path: \(options.fixture.path)") == true
                                  && copied?.contains("Title: Media Information Fixture") == true
                                  && copied?.contains("media-info-private.invalid") == true,
                                  "clipboard_path_and_tags")
        case .mediaInformationSwitch:
            try await verifyMediaInformationSwitch(panel)
        case .capture:
            guard let name = step.name, let tab = mediaInformationTab(step.expect),
                  let root = panel.contentView else { throw VerifyError("Missing Media Information capture") }
            panel.makeKeyAndOrderFront(nil)
            _ = panel.makeFirstResponder(nil)
            root.layoutSubtreeIfNeeded()
            panel.displayIfNeeded()
            let appearance = panel.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua])
            checkMediaInformation(panel.selectedTab == tab && appearance == (options.appearance == "dark"
                                  ? .darkAqua : .aqua), "capture_\(name)")
            let mode = try await captureUtilityImage(panel, name: name)
            observations.append([
                "name": name, "png": "\(name).png", "capture": mode, "window_id": panel.windowNumber,
                "tab": panel.selectedTab.title, "effective_appearance": appearance?.rawValue ?? "unknown",
                "content_width": root.bounds.width, "content_height": root.bounds.height,
                "source_generation": panel.presentation?.generation ?? 0,
                "path": panel.pathLabel.stringValue,
                "video_codec": mediaInformationRow(panel.presentation?.information?.streams, "Codec",
                                                   section: "Video") ?? "",
                "pixel_format": mediaInformationRow(panel.presentation?.information?.streams,
                                                    "Pixel Format", section: "Video") ?? "",
                "decoder_surface": mediaInformationRow(panel.presentation?.information?.streams,
                                                       "Decoder Surface", section: "Video") ?? "",
            ])
        default:
            throw VerifyError("Unsupported Media Information action \(step.action.rawValue)")
        }
    }

    private func verifyMediaInformationOpen() async throws {
        try await openMediaInformationFixture(options.fixture)
        guard let menu = app.menuBar?.menus[.file],
              let index = menu.items.firstIndex(where: { $0.playerCommandID == "media-info" }) else {
            throw VerifyError("The File menu has no Media Information command")
        }
        menu.update()
        menu.performActionForItem(at: index)
        guard let panel = app.mediaInformationPanel else { throw VerifyError("Media Information did not open") }
        menu.performActionForItem(at: index)
        checkMediaInformation(app.mediaInformationPanel === panel
                              && NSApp.windows.filter { $0.isVisible && $0 is MediaInformationPanel }.count == 1
                              && panel.sheetParent == nil && NSApp.modalWindow == nil && app.window.isVisible,
                              "single_nonmodal_panel")

        // Each observation by name, so a failure says which one is missing.
        func missing() -> [String] {
            let view = panel.presentation?.information
            let audio = view?.trackGroups.first { $0.kind == .audio }
            let subtitles = view?.trackGroups.first { $0.kind == .subtitle }
            let dynamicRange = view?.streams.flatMap(\.rows).first { $0.label == "Dynamic Range" }
            let checks: [(String, Bool)] = [
                ("resolution", mediaInformationRow(view?.streams, "Resolution") == "640 x 360"),
                ("container", mediaInformationRow(view?.streams, "Container")?.contains("Matroska") == true),
                ("chapters", mediaInformationRow(view?.streams, "Count") == "2"),
                ("title_tag", mediaInformationRow(view?.streams, "Title") == "Media Information Fixture"),
                ("hdr_row", dynamicRange?.value.contains("HDR") == true && dynamicRange?.highlight == true),
                ("codec", mediaInformationRow(view?.streams, "Codec", section: "Video") == "H.264 / AVC"),
                // The title the player shows for the item.
                ("title", view?.title.isEmpty == false && (snapshot.title == nil || view?.title == snapshot.title)),
                ("path", view?.path == options.fixture.path && panel.pathLabel.stringValue == options.fixture.path),
                ("audio_group", audio?.title == "Audio · 2 tracks" && audio?.tracks.count == 2
                    && audio?.tracks.first { $0.selected }?.badge != nil),
                ("subtitle_group", subtitles?.title == "Subtitle · 2 tracks"),
            ]
            return checks.filter { !$0.1 }.map(\.0)
        }
        let ready = try await waitUntil(timeout: 5) { missing().isEmpty }
        if !ready { print("OKP_VERIFY media information missing: \(missing().joined(separator: ", "))") }
        checkMediaInformation(ready, "observed_media")
    }

    private func verifyMediaInformationSwitch(_ panel: MediaInformationPanel) async throws {
        let fixture = options.fixture.deletingLastPathComponent().appendingPathComponent("media-information-next.mp4")
        let previous = panel.presentation
        let read = panel.readInformation
        if options.control == "media_information_source_refresh_disabled" {
            panel.readInformation = { previous }
        }
        try await openMediaInformationFixture(fixture)
        let updated = try await waitUntil(timeout: 4) {
            self.app.mediaInformationPanel === panel && panel.isVisible
                && panel.presentation?.generation != previous?.generation
                && panel.presentation?.information?.title == fixture.lastPathComponent
                && panel.presentation?.information?.trackGroups.isEmpty == true
                && panel.presentation?.information?.path == fixture.path
                && self.mediaInformationRow(panel.presentation?.information?.streams, "Resolution") == "320 x 180"
                && self.mediaInformationRow(panel.presentation?.information?.streams, "Count") == nil
                && self.mediaInformationRow(panel.presentation?.information?.streams, "Comment") == nil
        }
        checkMediaInformation(updated, "source_refresh")
        panel.readInformation = read
        panel.refresh()
        try await wait("replacement diagnostics ready", timeout: 5) {
            panel.presentation?.information?.title == fixture.lastPathComponent
        }
    }

    private func openMediaInformationFixture(_ fixture: URL) async throws {
        app.application(NSApp, open: [fixture])
        try await wait("media information fixture loaded") {
            self.snapshot.source?.location == fixture.path
                && (self.snapshot.status == .playing || self.snapshot.status == .paused)
        }
    }

    private func mediaInformationRow(_ sections: [MediaInfoSheet.Section]?, _ label: String,
                                     section: String? = nil) -> String? {
        sections?.filter { section == nil || $0.title == section }
            .flatMap(\.rows).first { $0.label == label }?.value
    }

    private func mediaInformationTab(_ expectation: VerificationScenario.Expectation?) -> MediaInformationTab? {
        switch expectation {
        case .mediaInformationStreams: .streams
        case .mediaInformationStats: .stats
        default: nil
        }
    }

    private func checkMediaInformation(_ condition: Bool, _ name: String) {
        if !condition { failures.append("media_information:\(name)") }
    }
}
