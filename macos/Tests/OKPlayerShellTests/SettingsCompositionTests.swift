import AppKit
import XCTest
@testable import OKPlayerShell

final class SettingsCompositionTests: XCTestCase {
    private enum FixtureError: Error { case wrongResult }

    private func makeWindow() throws -> SettingsWindow {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "settings/reply-settings.json")
        guard case .settings(let state) = reply.result else { throw FixtureError.wrongResult }
        let window = SettingsWindow(state: state)
        window.setContentSize(window.contentMinSize)
        return window
    }

    private func descendant(in root: NSView, named label: String) -> NSView? {
        if root.accessibilityLabel() == label { return root }
        for child in root.subviews {
            if let match = descendant(in: child, named: label) { return match }
        }
        return nil
    }

    @MainActor
    func testRivieraAndScopePersistAsLightAndDarkAndAutoFollowsTheMac() throws {
        let app = NSApplication.shared
        let original = app.appearance
        defer { app.appearance = original }
        let defaults = UserDefaults.standard
        let domain = UserDefaults.argumentDomain
        let saved = defaults.volatileDomain(forName: domain)
        defer {
            defaults.removeVolatileDomain(forName: domain)
            defaults.setVolatileDomain(saved, forName: domain)
        }
        var arguments = saved
        arguments["OKPlayerRivieraScope"] = true
        defaults.removeVolatileDomain(forName: domain)
        defaults.setVolatileDomain(arguments, forName: domain)

        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path, configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path,
            mpvOptions: [MpvOption(name: "vo", value: "null"), MpvOption(name: "ao", value: "null")])
        let suite = "OKPlayerAppearance-\(UUID().uuidString)"
        let local = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { local.removePersistentDomain(forName: suite) }
        let steps: [(AppearanceTheme, String, String)] = [
            (.auto, "Auto", "Riviera"), (.light, "Riviera", "Azure Light"),
            (.light, "Azure Light", "Scope"), (.dark, "Scope", "Auto"), (.auto, "Auto", "Riviera")
        ]
        for (savedTheme, selected, next) in steps {
            let client = try SessionClient(config: config)
            defer { client.close() }
            let settings = PlayerSettings(updateDefaults: nil, appearanceDefaults: try XCTUnwrap(UserDefaults(suiteName: suite)))
            settings.autoAppearance = NSAppearance(named: .darkAqua)
            settings.connect(client)
            let window = try XCTUnwrap(settings.prepareWindow(page: .appearance, rememberFrame: false))
            defer { settings.close() }
            XCTAssertFalse(window.isVisible)
            let content = try XCTUnwrap(window.contentView)
            let preview = try XCTUnwrap(descendant(in: content, named: "Player appearance preview"))
            let buttons = window.themeControl.choices
            XCTAssertEqual(buttons.map(\.title), ["Riviera", "Azure Light", "Scope", "Auto"])
            XCTAssertEqual(window.shownTheme, savedTheme)
            XCTAssertEqual(window.themeControl.selection, savedTheme)
            XCTAssertEqual(buttons.filter { $0.state == .on }.map(\.title), [selected])
            XCTAssertEqual(preview.accessibilityValue() as? String, savedTheme == .light ? selected : "Scope")
            window.setContentSize(window.contentMinSize)
            content.layoutSubtreeIfNeeded()
            for button in buttons {
                XCTAssertTrue(button.visibleRect.insetBy(dx: -1, dy: -1).contains(button.bounds), button.title)
            }
            if selected == "Azure Light" {
                settings.writeTheme = { _ in .failure(SessionClientError(description: "Read-only profile")) }
                try XCTUnwrap(buttons.first { $0.title == "Riviera" }).performClick(nil)
                XCTAssertEqual(buttons.filter { $0.state == .on }.map(\.title), ["Azure Light"])
                XCTAssertEqual(preview.accessibilityValue() as? String, "Azure Light")
                XCTAssertTrue(local.bool(forKey: "OKPlayerAzureLight"))
                settings.writeTheme = nil
            }
            let lightChange = next == "Azure Light"
                ? expectation(forNotification: .okPlayerLightVariantChanged, object: nil) : nil
            try XCTUnwrap(buttons.first { $0.title == next }).performClick(nil)
            if let lightChange { wait(for: [lightChange], timeout: 1) }
            XCTAssertEqual(buttons.filter { $0.state == .on }.map(\.title), [next])
            XCTAssertEqual(preview.accessibilityValue() as? String, next == "Auto" ? "Scope" : next)
            XCTAssertEqual(local.bool(forKey: "OKPlayerAzureLight"), next != "Riviera")
            settings.autoAppearance = NSAppearance(named: .aqua)
            XCTAssertEqual(preview.accessibilityValue() as? String, next == "Auto" ? "Azure Light" : next)
            if next == "Auto" {
                settings.autoAppearance = NSAppearance(named: .darkAqua)
                XCTAssertEqual(preview.accessibilityValue() as? String, "Scope")
                settings.autoAppearance = nil
                XCTAssertNil(app.appearance)
            }
        }
    }

    func testPlaybackSidebarHitTargetsAndAccessibilityOpenTheSamePage() throws {
        let window = try makeWindow()
        defer { window.close() }
        let root = try XCTUnwrap(window.contentView)
        let playback = try XCTUnwrap(window.railButtons.first { $0.page == .playback })
        for size in [window.contentMinSize, NSSize(width: 840, height: 570)] {
            window.setContentSize(size)
            root.layoutSubtreeIfNeeded()
            XCTAssertEqual(playback.accessibilityRole(), .radioButton)
            XCTAssertEqual(playback.accessibilityLabel(), "Playback")
            XCTAssertTrue(playback.acceptsFirstMouse(for: nil))
            for x in [CGFloat(21), playback.bounds.midX, playback.bounds.maxX - 8] {
                let point = playback.convert(NSPoint(x: x, y: playback.bounds.midY), to: root.superview)
                let target = try XCTUnwrap(root.hitTest(point) as? NSButton)
                XCTAssertTrue(target === playback)
                target.performClick(nil)
                XCTAssertEqual(window.selectedPage, .playback)
                XCTAssertNotNil(window.playbackPane)
                window.navigate(to: .appearance)
                root.layoutSubtreeIfNeeded()
            }
            XCTAssertTrue(playback.accessibilityPerformPress())
            XCTAssertEqual(window.selectedPage, .playback)
            XCTAssertEqual(window.railButtons.filter { $0.state == .on }.map(\.page), [.playback])
            window.navigate(to: .appearance)
        }
    }

    func testSectionsRevealCacheAndPrivacyWithoutDiscardingKaraokeEdits() throws {
        let window = try makeWindow()
        defer { window.close() }
        let root = try XCTUnwrap(window.contentView)
        window.navigate(to: .integration)
        root.layoutSubtreeIfNeeded()
        let service = try XCTUnwrap(window.karaokeServicePane)
        service.urlField.stringValue = "https://example.invalid/unsaved"
        let cache = try XCTUnwrap(window.replayCachePane)
        let button = try XCTUnwrap(descendant(in: root, named: "Go to section") as? NSPopUpButton)
        let menu = try XCTUnwrap(button.menu)
        for (section, control) in [("Privacy", window.privateSessionSwitch), ("Replay Cache", cache.enabledSwitch)] {
            let item = try XCTUnwrap(menu.item(withTitle: section))
            menu.performActionForItem(at: menu.index(of: item))
            root.layoutSubtreeIfNeeded()
            XCTAssertFalse(control.bounds.isEmpty)
            XCTAssertTrue(control.visibleRect.insetBy(dx: -1, dy: -1).contains(control.bounds), section)
            XCTAssertTrue(window.karaokeServicePane === service)
            XCTAssertEqual(service.urlField.stringValue, "https://example.invalid/unsaved")
        }
        window.navigate(to: .appearance)
        XCTAssertTrue(button.isHidden)
        XCTAssertEqual(button.numberOfItems, 0)
    }

    func testThemePreviewAndStyleSampleStayVisibleAndFollowConfirmedSettings() throws {
        let window = try makeWindow()
        defer { window.close() }
        let root = try XCTUnwrap(window.contentView)
        for appearance in [NSAppearance.Name.aqua, .darkAqua] {
            window.appearance = NSAppearance(named: appearance)
            window.navigate(to: .appearance)
            root.layoutSubtreeIfNeeded()
            let hero = try XCTUnwrap(descendant(in: root, named: "Player appearance preview"))
            XCTAssertGreaterThan(hero.visibleRect.width, 300)
            XCTAssertGreaterThan(hero.visibleRect.height, 140)
            XCTAssertEqual(hero.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]), appearance)
            let controls = window.themeControl
            XCTAssertTrue(controls.visibleRect.insetBy(dx: -1, dy: -1).contains(controls.bounds))
            XCTAssertFalse(hero.convert(hero.bounds, to: root).intersects(controls.convert(controls.bounds, to: root)))
        }
        window.navigate(to: .subtitles)
        root.layoutSubtreeIfNeeded()
        let pane = try XCTUnwrap(window.subtitlesPane)
        let sample = try XCTUnwrap(descendant(in: pane, named: "Subtitle preview"))
        XCTAssertGreaterThan(sample.visibleRect.height, 100)
        let original = sample.accessibilityValue() as? String
        var settings = SubtitleSettingsView.default
        settings.style = "Classic"
        settings.styleLabel = "Classic"
        settings.position = 90
        settings.scale = 1.4
        window.showSubtitles(settings, problem: nil)
        let changed = try XCTUnwrap(sample.accessibilityValue() as? String)
        XCTAssertTrue(changed.contains("Classic"))
        XCTAssertTrue(changed.contains("140%"))
        XCTAssertNotEqual(original, changed)
        window.showSubtitles(.default, problem: "Read-only profile")
        XCTAssertEqual(sample.accessibilityValue() as? String, original)
    }

    func testReplayStorageMeterUsesCommittedBytesAndTracksBudgetChanges() throws {
        let window = try makeWindow()
        defer { window.close() }
        window.navigate(to: .integration)
        let pane = try XCTUnwrap(window.replayCachePane)
        let bar = try XCTUnwrap(descendant(in: pane, named: "Replay cache storage used") as? NSProgressIndicator)
        var cache = ReplayCacheView.empty
        cache.capacityBytes = 2_147_483_648
        cache.usedBytes = 1_073_741_824
        cache.stagedBytes = 256
        window.showReplayCache(cache, problem: nil)
        XCTAssertFalse(bar.isIndeterminate)
        XCTAssertEqual(bar.doubleValue / bar.maxValue, 0.5)
        cache.capacityBytes = 4_294_967_296
        window.showReplayCache(cache, problem: nil)
        XCTAssertEqual(bar.doubleValue / bar.maxValue, 0.25)
        cache.capacityBytes = 0
        window.showReplayCache(cache, problem: nil)
        XCTAssertTrue(bar.isHidden)
    }
}
