import AppKit

@MainActor
extension VerifyRun {
    func performWindowStep(_ step: VerificationScenario.Step) async throws {
        guard let window = app.window, let controller = app.windowBehaviour, let video = app.video,
              let root = window.contentView, let screen = window.screen else {
            throw VerifyError("The window, display or player render plane is unavailable", blocked: true)
        }
        switch step.action {
        case .sizeWindow, .smallWorkArea:
            let area = screen.visibleFrame
            let small = step.action == .smallWorkArea
            let permitted = CGSize(width: min(area.width, small ? 750 : 1280),
                                   height: min(area.height, small ? 676 : 800))
            let workArea = WindowRect(inside: CGRect(
                x: area.midX - permitted.width / 2, y: area.midY - permitted.height / 2,
                width: permitted.width, height: permitted.height)).cgRect
            if small { controller.verificationWorkArea = workArea }
            let idle = small ? CGRect(x: workArea.minX + 20, y: workArea.minY + 24,
                                      width: min(520, workArea.width), height: min(410, workArea.height)) : workArea
            window.setFrame(idle, display: true)
            initialFrame = window.frame
        case .open, .openPortrait:
            let url = step.action == .open ? options.fixture
                : options.fixture.deletingLastPathComponent().appendingPathComponent("portrait.mp4")
            let before = swaps
            let expectsPortrait = step.action == .openPortrait
            let expects4K = step.action == .open && options.scenarioID == "window-fit"
            app.application(NSApp, open: [url])
            try await wait("opened \(url.lastPathComponent) via AppKit and swapped") {
                guard self.snapshot.source?.location == url.path, self.snapshot.status == .playing,
                      let geometry = self.snapshot.video, self.swaps > before else { return false }
                if expectsPortrait { return geometry.height > geometry.width }
                if expects4K { return geometry.width >= 3840 }
                return true
            }
        case .playTo:
            guard let seconds = step.seconds else { throw VerifyError("Missing playback timestamp") }
            try await wait("playback reached the reference checkpoint at \(seconds) s") {
                self.snapshot.status == .playing && (self.snapshot.timePos ?? -1) >= seconds
            }
        case .doubleClick:
            _ = try await waitUntil(timeout: 2) { self.snapshot.timePos != nil }
            preFullscreenFrame = window.frame
            preFullscreenTime = snapshot.timePos
            controller.onFullscreenChanged = { [weak self] entered in if entered { self?.fullscreenEntries += 1 } }
            let location = video.convert(NSPoint(x: video.bounds.midX, y: video.bounds.midY), to: nil)
            let before = swaps
            var started = false, active = false
            let start = NotificationCenter.default.addObserver(forName: NSWindow.willEnterFullScreenNotification,
                                                               object: window, queue: nil) { _ in started = true }
            defer { NotificationCenter.default.removeObserver(start) }
            active = NSApp.isActive && window.isKeyWindow
            for count in [1, 2] {
                for type: NSEvent.EventType in [.leftMouseDown, .leftMouseUp] {
                    guard let event = NSEvent.mouseEvent(with: type, location: location, modifierFlags: [],
                                                        timestamp: ProcessInfo.processInfo.systemUptime,
                                                        windowNumber: window.windowNumber, context: nil,
                                                        eventNumber: 0, clickCount: count,
                                                        pressure: type == .leftMouseDown ? 1 : 0) else {
                        throw VerifyError("Could not construct a video double-click")
                    }
                    window.sendEvent(event)
                }
            }
            // The negative control continues to the checkpoints even when the transition is absent.
            if options.control != "video_fullscreen_disabled" {
                try await wait("native fullscreen and a fresh video swap after double-click", state: {
                    "began \(started), ended \(self.fullscreenEntries), in fullscreen \(window.isInFullscreen), "
                        + "frame \(window.frame) of \(window.screen?.frame ?? .zero), swaps \(self.swaps - before), "
                        + "status \(self.snapshot.status), active at the click \(active), now \(NSApp.isActive)"
                }, condition: {
                    guard let currentScreen = window.screen else { return false }
                    return self.fullscreenEntries > 0 && controller.window.isInFullscreen
                        && self.sameFrame(window.frame, currentScreen.frame) && self.swaps > before
                })
            }
            if controller.isPinned && (fullscreenEntries != 1 || controller.window.level != .normal) {
                failures.append("window_float:fullscreen_level")
            }
        case .leaveFullscreen:
            if controller.window.isInFullscreen {
                try await perform(step)
                try await wait("restored normal window frame after fullscreen") {
                    !controller.window.isInFullscreen
                        && (self.preFullscreenFrame.map { self.sameFrame(window.frame, $0) } ?? true)
                }
            }
        case .waitForChromeHide:
            try await wait("playing with the OSC auto-hidden") {
                self.snapshot.status == .playing && !self.app.osc.isRevealed
            }
        case .pointerReveal, .pause:
            try await perform(step)
        case .closeMedia:
            guard let menu = app.menuBar?.menus[.file],
                  let index = menu.items.firstIndex(where: { $0.playerCommandID == "close-media" }) else {
                throw VerifyError("File > Close Media is unavailable")
            }
            menu.update()
            guard menu.items[index].isEnabled else { throw VerifyError("File > Close Media is disabled") }
            menu.performActionForItem(at: index)
            try await wait("restored idle screen via Close Media") { self.snapshot.source == nil && self.app.history.showsWelcome }
        case .resizeEdges:
            guard let area = controller.verificationWorkArea else { throw VerifyError("No small work area") }
            let original = window.frame
            // AppKit provides the proposed size to this delegate for all four edges.
            for (index, change) in [CGSize(width: 80, height: 0), CGSize(width: -50, height: 0),
                                    CGSize(width: 0, height: 115), CGSize(width: 0, height: -90)].enumerated() {
                let proposal = CGSize(width: original.width + change.width, height: original.height + change.height)
                let size = app.windowWillResize(window, to: proposal)
                var rect = CGRect(origin: original.origin, size: size)
                if index == 0 { rect.origin.x = original.maxX - size.width }
                if index == 3 { rect.origin.y = original.maxY - size.height }
                window.setFrame(rect, display: true)
                app.windowDidEndLiveResize(Notification(name: NSWindow.didEndLiveResizeNotification, object: window))
                root.layoutSubtreeIfNeeded()
                if !area.contains(window.frame) || !videoFitsAspect(video, controller: controller) {
                    failures.append("window_fit:edge_\(index)")
                }
            }
        case .pin, .unpin:
            let expected = step.action == .pin
            // The Window menu turns it on, and the pin in the row turns it off.
            if expected {
                guard controller.canTogglePin, let menu = app.pinItem.menu else {
                    throw VerifyError("Always on Top is missing from the Window menu")
                }
                menu.performActionForItem(at: menu.index(of: app.pinItem))
                try await wait("the pin shows in the top row") {
                    self.app.osc.noteActivity()
                    return self.app.browser.controls["browser.pin"] != nil
                }
            } else {
                app.osc.noteActivity()
                try await clickRow("browser.pin")
                try await wait("a click on the pin turns Always on Top off") { !controller.isPinned }
            }
            if controller.isPinned != expected || app.browser.chrome.pinned != expected ||
                (app.pinItem.state == .on) != expected { failures.append("window_float:pin_state") }
        case .overlapWindow:
            let overlap = testWindow ?? NSWindow(contentRect: .zero, styleMask: [.titled], backing: .buffered, defer: false)
            overlap.isReleasedWhenClosed = false
            let frame = window.frame
            overlap.setFrame(frame.insetBy(dx: frame.width / 4, dy: frame.height / 4), display: true)
            overlap.level = .normal
            overlap.orderFrontRegardless()
            testWindow = overlap
            try await wait("WindowServer mapped the overlapping normal-level window", blocked: true) {
                self.frontWindowIndex(overlap) != nil && self.frontWindowIndex(window) != nil
            }
        case .dragBackground:
            controller.allowWindowDrag = options.control != "window_drag_disabled"
            let welcome = app.history.firstRun
            try await wait("first-run Home is visible") { self.viewVisible(welcome) }
            root.layoutSubtreeIfNeeded()
            let before = window.frame
            let start = welcome.convert(NSPoint(x: 50, y: welcome.bounds.midY), to: nil)
            let offset = CGVector(dx: 60, dy: -40)
            try dragPointer(in: window, from: start, by: offset)
            let expected = before.offsetBy(dx: offset.dx, dy: offset.dy)
            if !sameFrame(window.frame, expected) { failures.append("window_drag:background_moves_window") }
            interactionChecks.append(["name": "drag-background", "window_before": dimensions(before),
                                      "window_after": dimensions(window.frame)])
        case .dragVideo:
            try await verifyVideoClicks(window, video: video)
            // #1012: a press and drag on the video moves the window and is not a click.
            controller.allowWindowDrag = options.control != "window_drag_disabled"
            let before = window.frame
            let playing = snapshot.status
            let start = video.convert(NSPoint(x: video.bounds.midX, y: video.bounds.midY), to: nil)
            let offset = CGVector(dx: 60, dy: -40)
            try dragPointer(in: window, from: start, by: offset)
            let moved = CGVector(dx: window.frame.minX - before.minX, dy: window.frame.minY - before.minY)
            if abs(moved.dx - offset.dx) > 1 || abs(moved.dy - offset.dy) > 1 || window.frame.size != before.size {
                failures.append("window_drag:video_moves_window")
            }
            // A held single click would pause after the double-click interval.
            try await Task.sleep(nanoseconds: UInt64((NSEvent.doubleClickInterval + 0.3) * 1_000_000_000))
            if snapshot.status != playing { failures.append("window_drag:no_click") }
            interactionChecks.append(["name": "drag-video", "window_before": dimensions(before),
                                 "window_after": dimensions(window.frame), "playback": snapshot.status.rawValue])
        case .dragScrubber:
            // The scrubber keeps its own drag: it seeks and the window stays.
            let scrubber = app.osc.scrubber
            guard viewVisible(scrubber) else { throw VerifyError("The scrubber is not visible for the drag") }
            let before = window.frame
            let start = scrubber.convert(NSPoint(x: scrubber.bounds.midX, y: scrubber.bounds.midY), to: nil)
            try dragPointer(in: window, from: start, by: CGVector(dx: 60, dy: 0))
            if !sameFrame(window.frame, before) { failures.append("window_drag:scrubber_keeps_window") }
            interactionChecks.append(["name": "drag-scrubber", "window_before": dimensions(before),
                                 "window_after": dimensions(window.frame)])
        case .capture:
            guard let name = step.name, let expected = step.expect else { throw VerifyError("Window checkpoint is missing fields") }
            try await captureWindow(name, expecting: expected, root: root, video: video, controller: controller)
        default:
            throw VerifyError("Unsupported window scenario action \(step.action.rawValue)")
        }
    }

    private func captureWindow(_ name: String, expecting expected: VerificationScenario.Expectation,
                               root: NSView, video: VideoView, controller: PlayerWindowController) async throws {
        let window = controller.window
        let title = controller.titleChrome
        // Player III displays the media title in the OSC. Waiting for the hidden
        // title-bar duplicate would outlast the OSC's auto-hide deadline.
        let transportTitle = expected == .playing || expected == .chromeHidden
            || expected == .landscape || expected == .portrait
        // Idle, the top row carries the destinations and no title.
        let label: NSView = transportTitle ? app.osc.titleLabel : app.browser.tabs
        func titleVisible() -> Bool {
            guard viewVisible(title), viewVisible(label), label.window === window, title.label.isHidden else { return false }
            if !transportTitle { return true }
            return app.osc.isRevealed && viewVisible(app.osc.panel)
                && app.osc.titleLabel.stringValue == title.title && app.osc.panel.bounds.contains(label.frame)
        }
        // Wait for transitions (chrome fade, playhead advance, window fit/restore) to settle
        // without masking negative-control assertion failures.
        switch expected {
        case .welcome, .playing, .chromeHidden:
            let expectsChrome = expected != .chromeHidden
            _ = try await waitUntil(timeout: 3) {
                root.layoutSubtreeIfNeeded()
                let lights = controller.trafficLights
                let chromeVisible = titleVisible()
                if expectsChrome {
                    return chromeVisible && lights.count == 3 && lights.allSatisfy(self.viewVisible)
                }
                return !chromeVisible && !lights.contains(where: self.viewVisible)
                    && title.isHidden && lights.allSatisfy(\.isHidden)
            }
        case .fullscreen, .restored:
            let fullscreen = expected == .fullscreen
            _ = try await waitUntil(timeout: 5) {
                root.layoutSubtreeIfNeeded()
                let progressing = self.snapshot.status == .playing
                    && (self.snapshot.timePos ?? 0) > (self.preFullscreenTime ?? 0)
                if self.options.control == "video_fullscreen_disabled" { return progressing }
                guard progressing, window.isInFullscreen == fullscreen else { return false }
                if fullscreen {
                    return !self.viewVisible(title) && self.viewVisible(self.app.osc.panel)
                }
                return self.preFullscreenFrame.map { self.sameFrame(window.frame, $0) } ?? true
            }
        case .landscape, .portrait:
            if options.control != "initial_fit_disabled" {
                _ = try await waitUntil(timeout: 3) {
                    root.layoutSubtreeIfNeeded()
                    guard let area = controller.verificationWorkArea else { return false }
                    return controller.lastFit != nil && area.contains(window.frame)
                        && self.videoFitsAspect(video, controller: controller)
                        && titleVisible()
                }
            }
        case .idle:
            _ = try await waitUntil(timeout: 3) {
                root.layoutSubtreeIfNeeded()
                return self.app.history.showsWelcome
                    && (self.initialFrame.map { self.sameFrame(window.frame, $0) } ?? true)
                    && titleVisible()
            }
        default:
            try await Task.sleep(nanoseconds: 150_000_000)
        }
        root.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
        guard let screen = window.screen else {
            throw VerifyError("The player lost its display at \(name)", blocked: true)
        }
        let titleRect = label.convert(label.bounds, to: root)
        let videoRect = video.convert(video.bounds, to: root)
        let hasVideo = snapshot.video != nil
        let chromeVisible = titleVisible()
        var facts: [String: Any] = [
            "name": name, "fullscreen": window.isInFullscreen, "fullscreen_entries": fullscreenEntries,
            "window_frame_points": dimensions(window.frame), "video_plane_points": dimensions(videoRect),
            "title_frame_points": dimensions(titleRect), "title": transportTitle ? app.osc.titleLabel.stringValue : title.title, "title_visible": chromeVisible,
            "title_surface": transportTitle ? "osc" : "tabs",
            "pinned": controller.isPinned,
            "window_level": window.level.rawValue, "playback": snapshot.status.rawValue,
            "time_seconds": snapshot.timePos ?? -1, "swap_count": swaps, "render_scale": 2,
        ]
        switch expected {
        case .welcome, .playing, .chromeHidden:
            let lights = controller.trafficLights
            let lightRects = lights.map { $0.convert($0.bounds, to: root) }
            let detail = app.osc.detailLabel
            let detailRect = detail.convert(detail.bounds, to: root)
            let offset = transportTitle ? abs(titleRect.minX - detailRect.minX)
                : (lightRects.map { abs($0.midY - titleRect.midY) }.max() ?? .infinity)
            let mediaTitle = snapshot.title ?? options.fixture.lastPathComponent
            let onscreen = screen.visibleFrame.contains(window.frame)
            let playback = expected != .welcome
            let expectsChrome = expected != .chromeHidden
            let oscVisible = viewVisible(app.osc.panel)
            if !onscreen || !sameFrame(videoRect, root.bounds) || !window.titlebarAppearsTransparent ||
                !window.styleMask.contains(.fullSizeContentView) || lights.count != 3 ||
                title.overVideo != playback || title.title != (playback ? mediaTitle : "OK Player") ||
                (playback ? (!hasVideo || oscVisible != expectsChrome) : !app.history.showsWelcome) {
                failures.append("window_chrome:\(name)")
            }
            if expectsChrome {
                let placed = transportTitle
                    ? viewVisible(detail) && titleRect.minY >= detailRect.maxY
                        && titleRect.midX < app.osc.playButton.convert(app.osc.playButton.bounds, to: root).midX
                    : titleRect.minX <= root.bounds.minX && titleRect.maxX >= root.bounds.maxX
                // The lights must return to the row each time the chrome reappears.
                let row = app.browser.tabs.convert(app.browser.tabs.bounds, to: root)
                let lightOffset = lightRects.map { abs($0.midY - row.midY) }.max() ?? .infinity
                facts["lights_row_offset_points"] = lightOffset.isFinite ? lightOffset : nil
                if !chromeVisible || !lights.allSatisfy(viewVisible) || !placed || offset > 1 || lightOffset > 1 {
                    failures.append("window_chrome:alignment:\(name)")
                }
            } else if chromeVisible || lights.contains(where: viewVisible) ||
                        !title.isHidden || !lights.allSatisfy(\.isHidden) {
                failures.append("window_chrome:auto_hide")
            }
            facts["native_lights"] = lightRects.map(dimensions)
            let offsetKey = transportTitle ? "title_leading_offset_points" : "title_center_offset_points"
            facts[offsetKey] = offset.isFinite ? offset : nil
            facts["osc_visible"] = oscVisible
        case .fullscreen, .restored:
            let fullscreen = expected == .fullscreen
            let screenFrame = screen.frame
            let fillsScreen = sameFrame(window.frame, screenFrame) && sameFrame(videoRect, root.bounds)
            let restored = preFullscreenFrame.map { sameFrame(window.frame, $0) } ?? false
            let progressing = snapshot.status == .playing && (snapshot.timePos ?? 0) > (preFullscreenTime ?? 0)
            let oscVisible = viewVisible(app.osc.panel)
            if window.isInFullscreen != fullscreen || fullscreenEntries != 1 || !progressing ||
                (fullscreen ? (!fillsScreen || chromeVisible || !oscVisible) : !restored) {
                failures.append("window_fullscreen:\(name)")
            }
            facts["screen_frame_points"] = dimensions(screenFrame)
            facts["normal_frame_restored"] = restored
            facts["osc_visible"] = oscVisible
        case .landscape, .portrait:
            guard let area = controller.verificationWorkArea, let geometry = snapshot.video else {
                throw VerifyError("Fit checkpoint lacks a work area or video geometry")
            }
            let fixtureMatches = expected == .landscape ? geometry.width >= 3840 : geometry.height > geometry.width
            let fitted = controller.lastFit != nil && area.contains(window.frame) && videoFitsAspect(video, controller: controller)
            if !fitted || !fixtureMatches || !chromeVisible { failures.append("window_fit:\(name)") }
            facts["work_area_points"] = dimensions(area)
            facts["minimum_frame_points"] = [window.minSize.width, window.minSize.height]
            if let requested = controller.lastFit { facts["fitted_content_points"] = dimensions(requested) }
            facts["source_video_pixels"] = [geometry.width, geometry.height]
        case .idle:
            if !app.history.showsWelcome || !(initialFrame.map { sameFrame(window.frame, $0) } ?? false) ||
                !chromeVisible { failures.append("window_fit:\(name)") }
        case .floating, .normal, .repinned:
            let pinned = expected != .normal
            guard let other = testWindow, let otherZ = frontWindowIndex(other), let ownZ = frontWindowIndex(window) else {
                throw VerifyError("WindowServer ordering unavailable", blocked: true)
            }
            if (expected == .repinned && (window.isInFullscreen || fullscreenEntries != 1)) ||
                controller.isPinned != pinned || window.level != (pinned ? .floating : .normal) ||
                (pinned ? ownZ >= otherZ : ownZ <= otherZ) {
                failures.append("window_float:\(name)")
            }
            facts["player_stack_index"] = ownZ
            facts["overlap_stack_index"] = otherZ
        default:
            throw VerifyError("Unsupported window expectation")
        }
        let width = Int((root.bounds.width * 2).rounded())
        let height = Int((root.bounds.height * 2).rounded())
        let image: CGImage
        if let compositor = await captureCompositor(width: width, height: height) {
            image = compositor
            facts["capture"] = "window_compositor_2x"
        } else {
            var frame: CGImage?
            if hasVideo {
                let width = Int((videoRect.width * 2).rounded())
                let height = Int((videoRect.height * 2).rounded())
                guard let drawn = try await captureVideoFrame(video, width: width, height: height) else {
                    throw VerifyError("No live 2× libmpv frame at \(name)", blocked: true)
                }
                frame = drawn.image
            }
            guard let composite = windowComposite(root: root, video: video, frame: frame) else {
                throw VerifyError("Could not composite live AppKit planes at \(name)", blocked: true)
            }
            image = composite
            facts["capture"] = "app_composite_2x"
        }
        let file = options.output.appendingPathComponent(name + ".png")
        let bitmap = NSBitmapImageRep(cgImage: image)
        if options.scenarioID == "window-chrome", expected != .welcome {
            // The fixture paints a red marker at the video's top-left. Sample
            // it above the native buttons, well inside the rounded corner.
            // While the top row shows, its scrim darkens the marker. With
            // Reduce Transparency or Increase Contrast the row is solid black.
            let workspace = NSWorkspace.shared
            let solid = workspace.accessibilityDisplayShouldReduceTransparency
                || workspace.accessibilityDisplayShouldIncreaseContrast
            let covered = viewVisible(app.browser.tabs)
            let videoAtTop = bitmap.colorAt(x: 46, y: 10)?.usingColorSpace(.sRGB).map { pixel in
                let other = max(pixel.greenComponent, pixel.blueComponent)
                if covered && solid { return max(pixel.redComponent, other) < 0.1 && sameFrame(videoRect, root.bounds) }
                if covered { return pixel.redComponent > 0.25 && pixel.redComponent > 3 * other }
                return pixel.redComponent > 0.6 && other < 0.35
            } ?? false
            facts["top_row_over_video"] = covered ? (solid ? "solid" : "scrim") : "hidden"
            facts["video_visible_at_top_edge"] = videoAtTop
            if !videoAtTop { failures.append("window_chrome:top_edge:\(name)") }
        }
        guard let png = bitmap.representation(using: .png, properties: [:]) else {
            throw VerifyError("Could not encode window PNG", blocked: true)
        }
        try png.write(to: file)
        facts["png"] = file.lastPathComponent
        facts["png_pixels"] = [image.width, image.height]
        observations.append(facts)
        print("OKP_VERIFY captured \(name)")
    }

    /// Measure dispatch through AppKit and the first matching status delivered
    /// to the shell separately. Neither time measures physical display latency.
    private func verifyVideoClicks(_ window: NSWindow, video: VideoView) async throws {
        let point = video.convert(NSPoint(x: video.bounds.midX, y: video.bounds.midY), to: nil)
        let clock = ProcessInfo.processInfo
        for target in [Status.paused, .playing] {
            func mouse(_ type: NSEvent.EventType) throws -> NSEvent {
                guard let event = NSEvent.mouseEvent(with: type, location: point, modifierFlags: [],
                                                    timestamp: clock.systemUptime, windowNumber: window.windowNumber,
                                                    context: nil, eventNumber: 0, clickCount: 1,
                                                    pressure: type == .leftMouseUp ? 0 : 1) else {
                    throw VerifyError("Could not construct a video click")
                }
                return event
            }
            window.sendEvent(try mouse(.leftMouseDown))
            let release = try mouse(.leftMouseUp)
            let start = clock.systemUptime
            window.sendEvent(release)
            let returned = clock.systemUptime
            guard case .snapshot(let state)? = app.client?.query(.snapshot), state.status == target else {
                throw VerifyError("The video click was not dispatched before mouseUp returned")
            }
            guard try await waitUntil(timeout: 2, intervalNs: 1_000_000, condition: {
                self.snapshot.status == target
            }) else { throw VerifyError("The click did not reach the player window") }
            interactionChecks.append(["name": "video-click-\(target.rawValue)",
                                      "mouse_up_return_ms": (returned - start) * 1000,
                                      "status_ms": (clock.systemUptime - start) * 1000])
        }
    }

    /// Press at `start` (window coordinates), drag in steps to `offset` points
    /// away on screen and release, as AppKit delivers a pointer drag to the window.
    private func dragPointer(in window: NSWindow, from start: NSPoint, by offset: CGVector) throws {
        let origin = window.convertPoint(toScreen: start)
        let steps = 6
        var events: [(NSEvent.EventType, CGPoint)] = [(.leftMouseDown, origin)]
        for index in 1...steps {
            let fraction = CGFloat(index) / CGFloat(steps)
            events.append((.leftMouseDragged, CGPoint(x: origin.x + offset.dx * fraction,
                                                      y: origin.y + offset.dy * fraction)))
        }
        events.append((.leftMouseUp, CGPoint(x: origin.x + offset.dx, y: origin.y + offset.dy)))
        for (type, screenPoint) in events {
            // Each event is placed against the window's current frame, as the
            // window server does while the window follows the pointer.
            guard let event = NSEvent.mouseEvent(with: type, location: window.convertPoint(fromScreen: screenPoint),
                                                 modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                                                 windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                                 clickCount: 1, pressure: type == .leftMouseUp ? 0 : 1) else {
                throw VerifyError("Could not construct a pointer drag")
            }
            window.sendEvent(event)
        }
    }

    private func viewVisible(_ view: NSView) -> Bool {
        !view.isHiddenOrHasHiddenAncestor && view.alphaValue > 0.99 && !view.bounds.isEmpty
    }

    private func videoFitsAspect(_ video: VideoView, controller: PlayerWindowController) -> Bool {
        guard let geometry = snapshot.video, geometry.height > 0 else { return false }
        let ratio = CGFloat(geometry.width) / CGFloat(geometry.height)
        let size = video.bounds.size
        if abs(size.width - size.height * ratio) <= 2 { return true }
        // A viewport at the minimum control width can legitimately pillarbox a portrait.
        return ratio < 1 && abs(controller.window.frame.width - controller.window.minSize.width) <= 1
            && size.width > size.height * ratio
    }

    func sameFrame(_ lhs: CGRect, _ rhs: CGRect) -> Bool {
        abs(lhs.minX - rhs.minX) <= 1 && abs(lhs.minY - rhs.minY) <= 1 &&
            abs(lhs.width - rhs.width) <= 1 && abs(lhs.height - rhs.height) <= 1
    }

    private func frontWindowIndex(_ window: NSWindow) -> Int? {
        let rows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as? [[String: Any]]
        return rows?.firstIndex { ($0[kCGWindowNumber as String] as? Int) == window.windowNumber }
    }
}
