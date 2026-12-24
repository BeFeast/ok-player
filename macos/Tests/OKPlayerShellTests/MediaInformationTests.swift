import AppKit
import XCTest
@testable import OKPlayerShell

final class MediaInformationTests: XCTestCase {
    static let fixtures = ["media_information/query.json", "media_information/reply.json",
                           "media_information/youtube.json", "media_information/query-with-page.json",
                           "media_information/web-page.json"]

    func testHeadlinesKeepDuplicateTagsAndPartialMeasurementsInTheirOwnSections() {
        let tag = MediaInfoSheet.Row(label: "Resolution", value: "custom tag", highlight: false)
        let resolution = MediaInfoSheet.Row(label: "Resolution", value: "640 x 360", highlight: false)
        let hdr = MediaInfoSheet.Row(label: "Dynamic Range", value: "HDR", highlight: true)
        let duration = MediaInfoSheet.Row(label: "Duration", value: "00:45", highlight: false)
        let streams = MediaReadings([
            .init(title: "Tags", rows: [tag, tag]),
            .init(title: "File", rows: [duration]),
            .init(title: "Video", rows: [resolution, hdr]),
        ], tab: .streams)
        XCTAssertEqual(streams.headline, [resolution, duration])
        XCTAssertEqual(streams.details, [.init(title: "Tags", rows: [tag, tag]),
                                          .init(title: "Video", rows: [hdr])])

        let dropped = MediaInfoSheet.Row(label: "Dropped Frames", value: "0", highlight: false)
        let stats = MediaReadings([.init(title: "Live · Performance", rows: [dropped])], tab: .stats)
        XCTAssertEqual(stats.headline, [dropped])
        XCTAssertTrue(stats.details.isEmpty)
        XCTAssertTrue(MediaReadings([], tab: .stats).headline.isEmpty)
    }

    func testSharedMediaInformationDocuments() throws {
        let query = QueryEnvelope(query: .mediaInformation(appBuild: "1.4.0 (abc1234)", platform: "macOS / libmpv"))
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, Self.fixtures[0]), query)
        XCTAssertEqual(try GoldenFixtures.encodedObject(query), try GoldenFixtures.object(Self.fixtures[0]))

        let reply = try GoldenFixtures.decode(QueryReply.self, Self.fixtures[1])
        guard case .mediaInformation(let generation, let status, let info?) = reply.result else {
            return XCTFail("Expected a ready Media Information reply")
        }
        XCTAssertEqual(generation, 4)
        XCTAssertEqual(status, .paused)
        XCTAssertEqual(info.title, "Example")
        XCTAssertNil(info.youtube)
        XCTAssertEqual(info.path, "/media/example.mkv")
        XCTAssertEqual(info.streams.first?.rows.first?.value, "Matroska / WebM")
        let video = try XCTUnwrap(info.streams.first { $0.title == "Video" })
        XCTAssertEqual(video.rows.first { $0.label == "Pixel Format" }?.value, "p010")
        XCTAssertEqual(video.rows.first?.highlight, false)
        let audio = try XCTUnwrap(info.trackGroups.first)
        XCTAssertEqual(audio.kind, .audio)
        XCTAssertEqual(audio.title, "Audio · 1 track")
        XCTAssertEqual(audio.tracks.first?.idLabel, "#0:1")
        XCTAssertEqual(audio.tracks.first?.badge, "DEFAULT")
        XCTAssertNil(info.streamsEmpty)
        XCTAssertEqual(info.stats.map(\.title), ["Live · Performance", "Display · Output"])
        XCTAssertEqual(info.stats.last?.rows.first?.value, "1.0 s")
        XCTAssertTrue(info.clipboardText.contains("Path: /media/example.mkv"))
        XCTAssertTrue(info.clipboardText.contains("Title: Example"))
        XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object(Self.fixtures[1]))
    }

    @MainActor
    func testYouTubeDescriptionAndBrowserFollowTheCurrentGeneration() throws {
        _ = NSApplication.shared
        let query = QueryEnvelope(query: .mediaInformationWithPage(appBuild: "test", platform: "macOS / libmpv"))
        XCTAssertEqual(try GoldenFixtures.encodedObject(query), try GoldenFixtures.object(Self.fixtures[3]))
        let reply = try GoldenFixtures.decode(QueryReply.self, Self.fixtures[2])
        XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object(Self.fixtures[2]))
        guard case .mediaInformationWithPage(let generation, let status, let info?) = reply.result else {
            return XCTFail("Expected YouTube media information")
        }
        var next = MediaInformationPresentation(generation: generation, status: status, information: info)
        let panel = MediaInformationPanel { next }
        defer { panel.close() }
        var opened: [String] = []
        panel.openInBrowser = { opened.append($0.absoluteString) }
        panel.refresh()
        let tab = MediaInformationTab.videoDescription.rawValue
        XCTAssertEqual(panel.tabs.label(forSegment: tab), "About")
        panel.tabs.selectedSegment = tab
        let select = try XCTUnwrap(panel.tabs.action)
        XCTAssertTrue(NSApp.sendAction(select, to: panel.tabs.target, from: panel.tabs))
        XCTAssertEqual(panel.displayedDescription, "First line\n\n第二行 1:20 https://example.org/a")
        XCTAssertTrue(panel.browserButton.isEnabled)
        XCTAssertFalse(panel.browserButton.isHidden)
        let open = try XCTUnwrap(panel.browserButton.action)
        XCTAssertTrue(NSApp.sendAction(open, to: panel.browserButton.target, from: panel.browserButton))
        XCTAssertEqual(opened, ["https://www.youtube.com/watch?v=fixture0001"])

        // The next video already loaded between the last timer tick and the click.
        let page = "https://www.youtube.com/watch?v=fixture0002"
        var second = MediaInfoSheet(title: "Second", path: page, streams: [], trackGroups: [], streamsEmpty: nil,
                                    stats: [], statsEmpty: nil, clipboardText: "Second",
                                    youtube: .init(pageUrl: page, description: nil))
        next = .init(generation: generation + 1, status: .paused, information: second)
        XCTAssertTrue(NSApp.sendAction(open, to: panel.browserButton.target, from: panel.browserButton))
        XCTAssertEqual(opened.count, 1)
        XCTAssertNil(panel.displayedDescription)
        XCTAssertTrue(panel.browserButton.isEnabled)
        XCTAssertTrue(NSApp.sendAction(open, to: panel.browserButton.target, from: panel.browserButton))
        XCTAssertEqual(opened.last, page)

        second.youtube = .init(pageUrl: page, description: "Full description")
        next = .init(generation: generation + 1, status: .paused, information: second)
        panel.refresh()
        XCTAssertEqual(panel.displayedDescription, "Full description")
        next = .init(generation: generation + 2, status: .opening, information: nil)
        XCTAssertTrue(NSApp.sendAction(open, to: panel.browserButton.target, from: panel.browserButton))
        XCTAssertEqual(opened.count, 2)
        XCTAssertNil(panel.displayedDescription)
        XCTAssertFalse(panel.browserButton.isEnabled)
        XCTAssertTrue(panel.browserButton.isHidden)
        XCTAssertEqual(panel.tabs.segmentCount, 2)
        XCTAssertEqual(panel.selectedTab, .streams)
    }

    /// Between two videos there is no page for a moment.
    @MainActor
    func testAboutComesBackWithTheNextVideoUnlessAnotherTabWasChosen() throws {
        _ = NSApplication.shared
        func video(_ id: String) -> MediaInfoSheet {
            let page = "https://www.youtube.com/watch?v=\(id)"
            return MediaInfoSheet(title: id, path: page, streams: [], trackGroups: [], streamsEmpty: nil,
                                  stats: [], statsEmpty: nil, clipboardText: id,
                                  youtube: .init(pageUrl: page, description: id))
        }
        var next = MediaInformationPresentation(generation: 1, status: .playing, information: video("fixture0001"))
        let panel = MediaInformationPanel { next }
        defer { panel.close() }
        let select = try XCTUnwrap(panel.tabs.action)
        func choose(_ tab: MediaInformationTab) {
            panel.tabs.selectedSegment = tab.rawValue
            XCTAssertTrue(NSApp.sendAction(select, to: panel.tabs.target, from: panel.tabs))
        }
        panel.refresh()
        choose(.videoDescription)

        next = .init(generation: 2, status: .opening, information: nil)
        panel.refresh()
        XCTAssertEqual(panel.selectedTab, .streams)
        next = .init(generation: 2, status: .playing, information: video("fixture0002"))
        panel.refresh()
        XCTAssertEqual(panel.selectedTab, .videoDescription)
        XCTAssertEqual(panel.tabs.selectedSegment, MediaInformationTab.videoDescription.rawValue)
        XCTAssertEqual(panel.displayedDescription, "fixture0002")

        next = .init(generation: 3, status: .opening, information: nil)
        panel.refresh()
        choose(.stats)
        next = .init(generation: 3, status: .playing, information: video("fixture0003"))
        panel.refresh()
        XCTAssertEqual(panel.selectedTab, .stats)
    }

    @MainActor
    func testAboutShowsTheWholeTitleDescriptionAndWatchPageFacts() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, Self.fixtures[2])
        guard case .mediaInformationWithPage(let generation, let status, let decoded?) = reply.result else {
            return XCTFail("Expected YouTube media information")
        }
        let youtube = try XCTUnwrap(decoded.youtube)
        XCTAssertEqual(youtube.channel, "Fixture Channel")
        XCTAssertEqual(youtube.published, "2026-12-20")
        XCTAssertEqual(youtube.viewCount, 1_234_567)
        XCTAssertEqual(youtube.likeCount, 890)
        XCTAssertEqual(youtube.categories, ["Music"])
        XCTAssertEqual(youtube.tags, ["live", "encore"])

        // A title far wider than the panel header, and a duration row.
        let title = String(repeating: "A very long video title ", count: 12)
        let info = MediaInfoSheet(title: title, path: decoded.path,
                                  streams: [.init(title: "File", rows: [
                                      .init(label: "Duration", value: "01:02:03", highlight: false)])],
                                  trackGroups: [], streamsEmpty: nil, stats: [], statsEmpty: nil,
                                  clipboardText: "", youtube: youtube)
        let about = VideoAbout(title: info.title, page: youtube, duration: "01:02:03",
                               locale: Locale(identifier: "en_US"))
        XCTAssertEqual(about.title, title)
        XCTAssertEqual(about.channel, "Fixture Channel")
        XCTAssertEqual(about.facts.map(\.label), ["Published", "Views", "Likes", "Duration"])
        XCTAssertEqual(about.facts.map(\.value), ["December 20, 2026", "1,234,567", "890", "01:02:03"])
        XCTAssertEqual(about.description, "First line\n\n第二行 1:20 https://example.org/a")

        let panel = MediaInformationPanel {
            MediaInformationPresentation(generation: generation, status: status, information: info)
        }
        defer { panel.close() }
        panel.present(selecting: .videoDescription)
        XCTAssertEqual(panel.selectedTab, .videoDescription)
        XCTAssertEqual(panel.tabs.selectedSegment, MediaInformationTab.videoDescription.rawValue)
        XCTAssertEqual(panel.displayedAbout?.title, title)
        XCTAssertEqual(panel.displayedAbout?.facts.count, 4)
        XCTAssertEqual(panel.displayedDescription, "First line\n\n第二行 1:20 https://example.org/a")
    }

    @MainActor
    func testAboutIsOfferedOnlyForAVerifiedWatchPage() throws {
        _ = NSApplication.shared
        let local = MediaInfoSheet(title: "Movie", path: "/media/movie.mkv", streams: [], trackGroups: [],
                                   streamsEmpty: nil, stats: [], statsEmpty: nil, clipboardText: "", youtube: nil)
        XCTAssertNil(local.videoAbout)
        let panel = MediaInformationPanel {
            MediaInformationPresentation(generation: 1, status: .playing, information: local)
        }
        defer { panel.close() }
        panel.present(selecting: .videoDescription)
        XCTAssertEqual(panel.tabs.segmentCount, 2)
        XCTAssertEqual(panel.selectedTab, .streams)
        XCTAssertNil(panel.displayedAbout)

        let page = "https://www.youtube.com/watch?v=fixture0001"
        let bare = MediaInfoSheet(title: "Video", path: page, streams: [], trackGroups: [], streamsEmpty: nil,
                                  stats: [], statsEmpty: nil, clipboardText: "",
                                  youtube: .init(pageUrl: page, description: nil))
        let about = try XCTUnwrap(bare.videoAbout)
        XCTAssertEqual(about.facts, [])
        XCTAssertNil(about.description)
        XCTAssertNil(MediaInfoSheet(title: "Video", path: "https://example.test/watch", streams: [], trackGroups: [],
                                    streamsEmpty: nil, stats: [], statsEmpty: nil, clipboardText: "",
                                    youtube: .init(pageUrl: page, description: "Elsewhere")).videoAbout)
    }

    func testDescriptionDrawsTheCoresPiecesAndKeepsTheTextIntact() {
        let drawn = VideoAbout.attributed([
            .init(text: "Intro "), .init(text: "1:20", seconds: 80), .init(text: " <b>é</b> "),
            .init(text: "example.com", url: "https://example.com"),
            .init(text: " file", url: "file:///etc/passwd"),
        ])
        XCTAssertEqual(String(drawn.characters), "Intro 1:20 <b>é</b> example.com file")
        let links = drawn.runs.compactMap { run in run.link.map { ($0, String(drawn[run.range].characters)) } }
        XCTAssertEqual(links.map(\.1), ["1:20", "example.com"])
        XCTAssertEqual(links.first.flatMap { VideoAbout.seconds(from: $0.0) }, 80)
        XCTAssertEqual(links.last?.0.absoluteString, "https://example.com")
        XCTAssertNil(links.last.flatMap { VideoAbout.seconds(from: $0.0) })
    }

    @MainActor
    func testTimeCodesSeekTheShownVideoAndOnlyWebLinksReachTheBrowser() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, Self.fixtures[2])
        guard case .mediaInformationWithPage(let generation, let status, let info?) = reply.result else {
            return XCTFail("Expected YouTube media information")
        }
        let about = try XCTUnwrap(info.videoAbout)
        XCTAssertEqual(about.channelPage?.absoluteString, "https://www.youtube.com/channel/UCaaaaaaaaaaaaaaaaaaaaaa")
        let links = VideoAbout.attributed(about.parts).runs.compactMap { $0.link }
        XCTAssertEqual(links.count, 2)

        var next = MediaInformationPresentation(generation: generation, status: status, information: info)
        let panel = MediaInformationPanel { next }
        defer { panel.close() }
        var opened: [String] = []
        var sought: [Double] = []
        panel.openInBrowser = { opened.append($0.absoluteString) }
        panel.seek = { sought.append($0) }
        panel.refresh()
        for link in links { panel.follow(link) }
        XCTAssertEqual(sought, [80])
        XCTAssertEqual(opened, ["https://example.org/a"])
        for address in ["file:///etc/passwd", "javascript:alert(1)", "okplayer://open"] {
            panel.follow(try XCTUnwrap(URL(string: address)))
        }
        XCTAssertEqual(opened.count, 1)

        // The next video loaded between the last timer tick and the click.
        next = .init(generation: generation + 1, status: .playing, information: info)
        for link in links { panel.follow(link) }
        XCTAssertEqual(sought, [80])
    }

    @MainActor
    func testAFacebookVideoHasItsAboutTabAndBrowserAction() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, Self.fixtures[4])
        XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object(Self.fixtures[4]))
        guard case .mediaInformationWithPage(let generation, let status, let info?) = reply.result else {
            return XCTFail("Expected Facebook media information")
        }
        let panel = MediaInformationPanel { .init(generation: generation, status: status, information: info) }
        defer { panel.close() }
        var opened: [String] = []
        panel.openInBrowser = { opened.append($0.absoluteString) }
        panel.refresh()
        XCTAssertEqual(panel.tabs.segmentCount, 3)
        XCTAssertFalse(panel.browserButton.isHidden)
        XCTAssertEqual(panel.browserButton.toolTip, "Open this video on Facebook in the default browser")
        let open = try XCTUnwrap(panel.browserButton.action)
        XCTAssertTrue(NSApp.sendAction(open, to: panel.browserButton.target, from: panel.browserButton))
        XCTAssertEqual(opened, ["https://www.facebook.com/reel/123"])
        let about = try XCTUnwrap(info.videoAbout)
        XCTAssertEqual(about.channel, "Some Page")
        XCTAssertEqual(about.channelPage?.absoluteString, "https://www.facebook.com/100")
        XCTAssertEqual(about.facts.map(\.label), ["Published"])
        XCTAssertEqual(about.parts.last?.seconds, 5)

        for address in ["https://www.facebook.com.evil.test/reel/1", "https://user@www.facebook.com/reel/1",
                        "http://www.facebook.com/reel/1", "https://www.instagram.com/p/a?next=//evil.test"] {
            let other = MediaInfoSheet(title: "Video", path: address, streams: [], trackGroups: [], streamsEmpty: nil,
                                       stats: [], statsEmpty: nil, clipboardText: "",
                                       webPage: .init(site: "Facebook", pageUrl: address, description: nil))
            XCTAssertNil(other.publicPage, address)
        }
    }

    func testPublishedDateIsTheSameCalendarDayInEveryTimeZone() {
        let locale = Locale(identifier: "en_US")
        XCTAssertEqual(VideoAbout.publishedDate("2024-02-29", locale: locale), "February 29, 2024")
        XCTAssertEqual(VideoAbout.publishedDate("2026-01-01", locale: locale), "January 1, 2026")
        for invalid in ["2023-02-29", "20261220", "2026-12", "soon"] {
            XCTAssertNil(VideoAbout.publishedDate(invalid, locale: locale), invalid)
        }
    }

    func testBrowserRejectsUntrustedOrMismatchedMediaInformation() {
        let page = "https://www.youtube.com/watch?v=fixture0001"
        for address in [
            "file:///media/movie.mp4", "http://127.0.0.1:8096/stream",
            "https://www.youtube.com.example/watch?v=fixture0001",
            "https://user@www.youtube.com/watch?v=fixture0001", page + "&token=secret",
            page + "#fragment", "https://r1.googlevideo.com/videoplayback?sig=private",
            "https://www.youtube.com/watch?v=short",
        ] {
            let info = MediaInfoSheet(title: "Video", path: address, streams: [], trackGroups: [], streamsEmpty: nil,
                                      stats: [], statsEmpty: nil, clipboardText: "",
                                      youtube: .init(pageUrl: address, description: page))
            XCTAssertNil(info.youtubePage, address)
        }
        let stale = MediaInfoSheet(title: "Second", path: "https://www.youtube.com/watch?v=fixture0002",
                                   streams: [], trackGroups: [], streamsEmpty: nil, stats: [], statsEmpty: nil,
                                   clipboardText: "", youtube: .init(pageUrl: page, description: "First"))
        XCTAssertNil(stale.youtubePage)
    }

    func testHostedMediaInformationScenarioAndNegativeControlParseThroughCLI() throws {
        let scenario = GoldenFixtures.directory.deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("macos/verification/media-information.json")
        let args = [
            "--verify-scenario=\(scenario.path)", "--verify-fixture=media-information.mkv",
            "--verify-output=evidence", "--verify-profile=profile", "--verify-appearance=light",
        ]
        let normal = try XCTUnwrap(VerificationOptions(arguments: args))
        let negative = try XCTUnwrap(VerificationOptions(arguments: args + ["--verify-negative-control"]))
        XCTAssertEqual(normal.control, "none")
        XCTAssertEqual(negative.control, "media_information_source_refresh_disabled")
        let spec = try negative.readScenario()
        XCTAssertEqual(spec.id, negative.scenarioID)
        XCTAssertTrue(spec.steps.contains { $0.action == .mediaInformationSwitch })
    }

    @MainActor
    func testLongMediaTitleSharesTheHeaderWithTheTabsAtMinimumSize() throws {
        _ = NSApplication.shared
        let title = String(repeating: "Chapter title ", count: 16)
        let info = MediaInfoSheet(title: title, path: nil, streams: [], trackGroups: [], streamsEmpty: nil,
                                  stats: [], statsEmpty: nil, clipboardText: title)
        let panel = MediaInformationPanel { .init(generation: 1, status: .paused, information: info) }
        defer { panel.close() }
        panel.refresh()
        panel.setContentSize(panel.contentMinSize)
        let root = try XCTUnwrap(panel.contentView)
        root.layoutSubtreeIfNeeded()

        func titleField(in view: NSView) -> NSTextField? {
            if let field = view as? NSTextField, field.stringValue == title { return field }
            return view.subviews.lazy.compactMap { titleField(in: $0) }.first
        }
        let label = try XCTUnwrap(titleField(in: root))
        let source = label.convert(label.bounds, to: root)
        let tabs = panel.tabs.convert(panel.tabs.bounds, to: root)
        XCTAssertEqual(source.midY, tabs.midY, accuracy: 2)
        XCTAssertGreaterThan(source.width, 100)
        XCTAssertLessThan(source.maxX, tabs.minX)
        XCTAssertTrue(root.bounds.contains(tabs))
        XCTAssertEqual(label.toolTip, title)
    }

    @MainActor
    func testPanelDrivesNativeControlsAndClearsItsCopyActionOnReplacement() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, Self.fixtures[1])
        guard case .mediaInformation(let generation, let status, let info?) = reply.result else {
            return XCTFail("Expected a ready Media Information reply")
        }

        var next = MediaInformationPresentation(generation: generation, status: status, information: info)
        let panel = MediaInformationPanel { next }
        defer { panel.close() }
        panel.refresh()
        XCTAssertEqual(panel.selectedTab, .streams)
        XCTAssertTrue(panel.copyButton.isEnabled)
        XCTAssertEqual(panel.pathLabel.stringValue, "/media/example.mkv")
        XCTAssertTrue(panel.browserButton.isHidden)
        XCTAssertEqual(panel.tabs.segmentCount, 2)
        panel.tabs.selectedSegment = MediaInformationTab.stats.rawValue
        let action = try XCTUnwrap(panel.tabs.action)
        XCTAssertTrue(NSApp.sendAction(action, to: panel.tabs.target, from: panel.tabs))
        XCTAssertEqual(panel.selectedTab, .stats)

        next = MediaInformationPresentation(generation: generation + 1, status: .opening, information: nil)
        panel.refresh()
        XCTAssertEqual(panel.presentation, next)
        XCTAssertFalse(panel.copyButton.isEnabled)
        XCTAssertEqual(panel.pathLabel.stringValue, "")
        XCTAssertEqual(panel.selectedTab, .stats)
    }
}
