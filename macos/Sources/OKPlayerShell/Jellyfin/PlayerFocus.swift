import AppKit
import COKPCore

/// Fetch only for the currently open stream. All server work, including cast
/// selection and catalogue filtering, stays behind the Rust boundary.
enum FocusRequest {
    static func portrait(_ location: String, actor: Int) async -> Data? {
        guard let index = Int32(exactly: actor), !location.utf8.contains(0), !Task.isCancelled else { return nil }
        return await Task.detached(priority: .utility) {
            location.withCString { address -> Data? in
                guard let raw = okp_jellyfin_focus_portrait(address, index) else { return nil }
                defer { okp_string_free(raw) }
                return Data(base64Encoded: String(cString: raw))
            }
        }.value
    }

    /// Memory only, safe on every playback tick.
    static func onScreen(_ location: String, _ seconds: Double) -> FocusOverlay.OnScreen? {
        guard !location.utf8.contains(0), let raw = location.withCString({ okp_jellyfin_people($0, seconds) }) else { return nil }
        defer { okp_string_free(raw) }
        return try? JSONDecoder().decode(FocusOverlay.OnScreen.self, from: Data(bytes: raw, count: strlen(raw)))
    }

    static func read(_ location: String, actor: Int?) async -> Data? {
        guard !location.utf8.contains(0), let index = Int32(exactly: actor ?? -1),
              index >= -1, !Task.isCancelled else { return nil }
        return await Task.detached(priority: .userInitiated) {
            location.withCString { address -> Data? in
                guard let raw = okp_jellyfin_focus(address, index) else { return nil }
                defer { okp_string_free(raw) }
                return Data(bytes: raw, count: strlen(raw))
            }
        }.value
    }
}

extension PlayerApp {
    @MainActor var canShowFocus: Bool {
        guard !isBrowsingLibrary, !miniPlayer.isActive, !music.isActive, window?.attachedSheet == nil,
              let snapshot = client?.store.snapshot, snapshot.source?.isJellyfinStream == true || (snapshot.source == checkedFocusSource && localFocusMovie != nil) else { return false }
        return snapshot.status == .playing || snapshot.status == .paused
    }

    func makeFocusItem() -> NSMenuItem {
        let item = NSMenuItem(title: "In Focus", action: #selector(toggleFocus), keyEquivalent: "")
        item.image = NSImage(systemSymbolName: "person.2", accessibilityDescription: nil)
        item.target = self
        return item
    }

    /// Resting the pointer on the button opens the panel. A click that lands
    /// right after must not close it again.
    @MainActor func hoverFocus() {
        guard !focus.isVisible else { return }
        toggleFocus()
        focusHovered = focus.isVisible ? Date() : nil
    }

    @MainActor @objc func toggleFocus() {
        if focus.isVisible, let opened = focusHovered, Date().timeIntervalSince(opened) < 1.2 {
            focusHovered = nil
            syncFocusButton()
            return
        }
        focusHovered = nil
        if dismissFocus() { return }
        guard canShowFocus, let root = dropTarget?.content, let snapshot = client?.store.snapshot,
              let source = snapshot.source else { return }
        commandPopover.dismiss()
        tracks.dismissPopover()
        osc.dismissVolume()
        upNext.hide()
        osc.hideSeekPreview()
        focusLocation = source.location
        focus.originalAudio = snapshot.tracks.contains { $0.kind == .audio && $0.selected && !$0.external }
        focus.onClose = { [weak self] in self?.dismissFocus() }
        focus.show(in: root, positionSeconds: snapshot.timePos ?? 0, load: { [weak self] actor in
            guard self?.focusLocation == source.location else { return nil }
            if source.kind == .local { return self?.localFocusMovie }
            let data = await FocusRequest.read(source.location, actor: actor)
            guard !Task.isCancelled, self?.focusLocation == source.location,
                  self?.client?.store.snapshot.source == source else { return nil }
            return data
        }, portrait: { [weak self] index in
            guard self?.focusLocation == source.location else { return nil }
            guard source.isJellyfinStream else { return nil }
            let image = await FocusRequest.portrait(source.location, actor: index)
            guard !Task.isCancelled, self?.focusLocation == source.location,
                  self?.client?.store.snapshot.source == source else { return nil }
            return image
        }, people: { [weak self] seconds in
            self?.jellyfinLibrary.onScreen(source, at: seconds)
        }, seek: { [weak self] seconds in
            guard let self, focusLocation == source.location, client?.store.snapshot.source == source,
                  seconds.isFinite, seconds >= 0 else { return }
            _ = client?.dispatch(.seek(seconds: seconds, mode: .absolute, precision: .exact))
        })
        syncFocusButton()
        root.layoutSubtreeIfNeeded()
        skipIntro.update()
    }

    @MainActor @discardableResult func dismissFocus() -> Bool {
        guard focusLocation != nil else { return false }
        let visible = focus.isVisible
        focusLocation = nil
        focus.dismiss()
        syncFocusButton()
        skipIntro.update()
        return visible
    }

    @MainActor func syncFocusButton() {
        guard canShowFocus else {
            if let focusButton {
                osc.removeTrailingControl(focusButton)
                self.focusButton = nil
            }
            return
        }
        if focusButton == nil {
            let button = TransportOverlay.iconButton("person.2", "In Focus")
            button.target = self
            button.action = #selector(toggleFocus)
            button.toolTip = "In Focus · ⇧⌘J"
            button.isHidden = true
            let dwell = HoverDwell { [weak self] in self?.hoverFocus() }
            button.addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                                  owner: dwell, userInfo: nil))
            focusDwell = dwell
            osc.addTrailingControl(button, id: "in_focus") { [weak self] in
                guard let self else { return NSMenuItem() }
                let item = makeFocusItem()
                item.state = focus.isVisible ? .on : .off
                return item
            }
            focusButton = button
        }
        // The panel owns auto-hide and overflow. Keep the same target in
        // place when the viewer opens the cast so a second click closes it.
        let selected = focus.isVisible
        let state: NSControl.StateValue = selected ? .on : .off
        if let focusButton, focusButton.state != state {
            focusButton.state = state
            focusButton.contentTintColor = (selected ? PaletteRole.link : PaletteRole.text).transport
        }
    }

    @MainActor func updateFocus() {
        let current = client?.store.snapshot
        let source = current?.status == .playing || current?.status == .paused ? current?.source : nil
        if checkedFocusSource != source {
            checkedFocusSource = source
            localFocusMovie = nil
            if let source, source.kind == .local, !source.location.utf8.contains(0) {
                Task { [weak self] in
                    let result = await Task.detached(priority: .utility) {
                        source.location.withCString { path -> Data? in
                            guard let raw = okp_local_scene_movie(path) else { return nil }
                            defer { okp_string_free(raw) }
                            return Data(bytes: raw, count: strlen(raw))
                        }
                    }.value
                    guard let self, checkedFocusSource == source else { return }
                    localFocusMovie = result
                    syncFocusButton()
                }
            }
        }
        syncFocusButton()
        guard let focusLocation else { return }
        guard focus.isVisible, let snapshot = client?.store.snapshot,
              snapshot.source?.location == focusLocation,
              snapshot.status == .playing || snapshot.status == .paused else {
            dismissFocus()
            return
        }
        focus.originalAudio = snapshot.tracks.contains { $0.kind == .audio && $0.selected && !$0.external }
        focus.update(positionSeconds: snapshot.timePos ?? -1)
    }
}

/// Calls back when the pointer has rested on a control, not when it passes by.
final class HoverDwell: NSResponder {
    private let action: @MainActor () -> Void
    private var pending: Task<Void, Never>?

    init(_ action: @escaping @MainActor () -> Void) {
        self.action = action
        super.init()
    }

    required init?(coder: NSCoder) { nil }

    override func mouseEntered(with event: NSEvent) {
        pending?.cancel()
        pending = Task { @MainActor [action] in
            try? await Task.sleep(for: .milliseconds(400))
            if !Task.isCancelled { action() }
        }
    }

    override func mouseExited(with event: NSEvent) { pending?.cancel() }
}
