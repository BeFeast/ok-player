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
            if tab == .statistics {
                let before = mediaInformationRow(panel.presentation?.information?.statistics, "Position")
                let changed = try await waitUntil {
                    let next = self.mediaInformationRow(panel.presentation?.information?.statistics, "Position")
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
            checkMediaInformation(sent && pasteboard.changeCount != prior
                                  && copied == panel.presentation?.information?.clipboardText
                                  && copied?.contains("Matroska") == true
                                  && copied?.contains("Resolution: 640 x 360") == true
                                  && copied?.contains("media-info-private.invalid") == false
                                  && copied?.contains(options.fixture.deletingLastPathComponent().path) == false,
                                  "sanitized_clipboard")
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

        let ready = try await waitUntil(timeout: 5) {
            let view = panel.presentation?.information
            return self.mediaInformationRow(view?.streams, "Resolution") == "640 x 360"
                && self.mediaInformationRow(view?.summary, "Container")?.contains("Matroska") == true
                && self.mediaInformationRow(view?.summary, "Count") == "2"
                && self.mediaInformationRow(view?.summary, "Title") == "Media Information Fixture"
                && self.mediaInformationRow(view?.summary, "Average Bitrate") != nil
                && self.mediaInformationRow(view?.streams, "Dynamic Range")?.contains("HDR") == true
                && self.mediaInformationRow(view?.streams, "Codec", section: "Video") == "H.264 / AVC"
                && view?.tracks.filter { $0.kind == .audio }.count == 2
                && view?.tracks.filter { $0.kind == .subtitle }.count == 2
        }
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
                && panel.presentation?.information?.tracks.isEmpty == true
                && self.mediaInformationRow(panel.presentation?.information?.streams, "Resolution") == "320 x 180"
                && self.mediaInformationRow(panel.presentation?.information?.summary, "Count") == nil
                && self.mediaInformationRow(panel.presentation?.information?.summary, "Comment") == nil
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

    private func mediaInformationRow(_ sections: [MediaInformation.Section]?, _ label: String,
                                     section: String? = nil) -> String? {
        sections?.filter { section == nil || $0.title == section }
            .flatMap(\.rows).first { $0.label == label }?.value
    }

    private func mediaInformationTab(_ expectation: VerificationScenario.Expectation?) -> MediaInformationTab? {
        switch expectation {
        case .mediaInformationSummary: .summary
        case .mediaInformationStreams: .streams
        case .mediaInformationStatistics: .statistics
        default: nil
        }
    }

    private func checkMediaInformation(_ condition: Bool, _ name: String) {
        if !condition { failures.append("media_information:\(name)") }
    }
}
