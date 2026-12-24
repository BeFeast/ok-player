import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

/// Refuses every request of the shared URL session and remembers its host, so a
/// test sees what a view asks for and nothing leaves the computer.
private final class RequestedHosts: URLProtocol {
    private static let lock = NSLock()
    private static var hosts: Set<String> = []

    static var seen: Set<String> {
        lock.lock()
        defer { lock.unlock() }
        return hosts
    }

    override class func canInit(with request: URLRequest) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if let host = request.url?.host { hosts.insert(host) }
        return true
    }

    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() { client?.urlProtocol(self, didFailWithError: URLError(.notConnectedToInternet)) }
    override func stopLoading() {}
}

final class TrailerCardTests: XCTestCase {
    /// #1172: no external trailer host is contacted without a deliberate action.
    @MainActor
    func testTheFilmPageAsksYouTubeForNothingBeforeATrailerIsOpened() throws {
        _ = NSApplication.shared
        XCTAssertTrue(URLProtocol.registerClass(RequestedHosts.self))
        defer { URLProtocol.unregisterClass(RequestedHosts.self) }
        let page = try JSONDecoder().decode(MovieDetails.self, from: Data("""
        {"key":"page","cast":[],"crew":[],"links":[],"chapters":[],"trailers":[
          {"video":"abcdefghijk","url":"https://www.youtube.com/watch?v=abcdefghijk","name":"Teaser"}]}
        """.utf8))
        var opened: [String] = []
        // The picture below the trailers shows that a request would be seen.
        let view = VStack {
            MovieCredits(page: page, width: 640, trailer: { opened.append($0.url) }, start: { _ in })
            AsyncImage(url: URL(string: "https://control.invalid/picture.jpg"))
        }
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        host.frame = CGRect(x: 0, y: 0, width: 640, height: 400)
        let window = NSWindow(contentRect: host.frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        window.alphaValue = 0
        window.orderFront(nil)
        func settle(_ seconds: TimeInterval, until done: () -> Bool) {
            let deadline = Date().addingTimeInterval(seconds)
            while !done() && Date() < deadline {
                host.layoutSubtreeIfNeeded()
                window.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            }
        }
        settle(5) { RequestedHosts.seen.contains("control.invalid") }
        XCTAssertTrue(RequestedHosts.seen.contains("control.invalid"))
        settle(0.3) { false }
        XCTAssertEqual(RequestedHosts.seen.filter { $0.hasSuffix("ytimg.com") || $0.hasSuffix("youtube.com") }, [])
        XCTAssertTrue(opened.isEmpty)
    }
}
