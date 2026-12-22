import AppKit

extension PlayerApp {
    @MainActor var canMarkClip: Bool {
        guard let window, window.isKeyWindow, window.attachedSheet == nil, !isBrowsingLibrary,
              !PlayerInputRouter.isTextInput(window.firstResponder), !commandPopover.isShown,
              let snapshot = client?.store.snapshot else { return false }
        return Self.canMarkClip(in: snapshot)
    }

    /// Any playing video, local or online. The session explains a refusal.
    nonisolated static func canMarkClip(in snapshot: SessionSnapshot) -> Bool {
        guard snapshot.video != nil, snapshot.source != nil,
              let duration = snapshot.duration, duration.isFinite, duration > 0 else { return false }
        return snapshot.status == .playing || snapshot.status == .paused
    }

    @MainActor var hasClipStart: Bool {
        guard let mark = osc.scrubber.clipIn else { return false }
        return mark.generation == osc.scrubber.queryClip?()?.sourceGeneration
    }

    @MainActor @objc func markClipFromMenu(_ item: NSMenuItem) {
        if let event = NSApp.currentEvent, event.type == .keyDown && event.isARepeat { return }
        _ = markClip(start: item.tag == 0)
    }

    @MainActor func markClip(start: Bool) -> Bool {
        guard canMarkClip, let client, let seconds = client.store.snapshot.timePos, seconds.isFinite,
              let view = osc.scrubber.queryClip?(), let generation = view.sourceGeneration
        else { return false }
        guard view.sourceEligible, !view.job.state.isActive else {
            statusLayer.show(toast: view.sourceReason ?? view.job.statusLabel)
            return true
        }
        if start {
            guard let duration = view.sourceDuration, duration.isFinite, duration > 0 else { return false }
            osc.scrubber.clipIn = (generation, seconds, min(1, max(0, seconds / duration)))
            osc.noteActivity()
            statusLayer.show(toast: "Clip start marked · Seek or play to the end, then press O")
        } else if let clipStart = osc.scrubber.clipIn, clipStart.generation == generation {
            guard seconds > clipStart.seconds else {
                statusLayer.show(toast: "Move past the clip start, then press O")
                return true
            }
            finishClip(generation: clipStart.generation, start: clipStart.seconds, end: seconds)
        } else {
            statusLayer.show(toast: "Press I to mark the start of a clip first")
        }
        return true
    }

    @MainActor func finishClip(generation: UInt64, start: Double, end: Double) {
        guard let client, let window, window.attachedSheet == nil, !isBrowsingLibrary,
              case .clipExport(let view)? = client.query(.clipExport()), generation == view.sourceGeneration,
              start.isFinite, end.isFinite, start >= 0, start < end else { return }
        guard view.sourceEligible, !view.job.state.isActive else {
            statusLayer.show(toast: view.sourceReason ?? view.job.statusLabel)
            return
        }
        osc.scrubber.resetClipMark()
        osc.hideSeekPreview()
        if client.store.snapshot.status == .playing { _ = client.dispatch(.setPaused(paused: true)) }
        openClipExportSheet(selection: start...end)
    }
}
