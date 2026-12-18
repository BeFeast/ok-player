import AppKit

@MainActor
extension VerifyRun {
    /// AppKit can enter a tracking loop while handling the link's mouseDown.
    /// Queue its matching release before the synchronous window dispatch.
    static func clickJellyfinSignInLink(
        in window: NSWindow,
        at point: CGPoint,
        postRelease: @MainActor (NSEvent) -> Void = { NSApp.postEvent($0, atStart: true) }
    ) throws {
        func event(_ type: NSEvent.EventType) throws -> NSEvent {
            guard let event = NSEvent.mouseEvent(with: type, location: point, modifierFlags: [],
                                                 timestamp: ProcessInfo.processInfo.systemUptime,
                                                 windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                                 clickCount: 1, pressure: type == .leftMouseUp ? 0 : 1) else {
                throw VerifyError("Could not construct a Jellyfin sign-in click")
            }
            return event
        }
        let down = try event(.leftMouseDown)
        postRelease(try event(.leftMouseUp))
        window.sendEvent(down)
    }

    /// Switch from the original one-field form while it is already in the
    /// player window. Never submit credentials or invoke an external service.
    func verifyJellyfinSignInTabOrder(
        _ window: NSWindow, capture: @MainActor (NSWindow, String) async throws -> Void
    ) async throws {
        guard let host = app.jellyfinHost, host.window === window, app.jellyfinLibrary.user == nil else {
            throw VerifyError("Expected the Jellyfin sign-in form")
        }
        func editors(in view: NSView) -> [NSTextField] {
            if view.isHiddenOrHasHiddenAncestor { return [] }
            if let field = view as? NSTextField, field.isEditable { return [field] }
            return view.subviews.flatMap { editors(in: $0) }
        }
        func fields() -> [NSTextField] {
            editors(in: host).sorted { $0.convert($0.bounds, to: nil).midY > $1.convert($1.bounds, to: nil).midY }
        }
        func editing(_ field: NSTextField) -> Bool {
            guard let editor = field.currentEditor() else { return false }
            return window.firstResponder === editor
        }
        func tab(back: Bool = false) throws {
            try pressKey(back ? "\u{19}" : "\t", code: 48, focusVideo: false,
                         modifiers: back ? .shift : [], throughApplication: true)
        }
        try await wait("Quick Connect initially has one server field", timeout: 3) { fields().count == 1 }
        // In the fixed-size verification window the link is below the
        // large Quick Connect button. The empty address keeps submission disabled.
        let server = fields()[0]
        let frame = server.convert(server.bounds, to: nil)
        try Self.clickJellyfinSignInLink(in: window, at: CGPoint(x: frame.midX, y: frame.midY - 77))
        try await wait("Use username and password added two fields", timeout: 3) { fields().count == 3 }
        let row = fields()
        guard row[2] is NSSecureTextField, window.makeFirstResponder(row[0]) else {
            throw VerifyError("Expected address, username and secure password fields")
        }
        let library = app.jellyfinLibrary
        let address = "video.example.invalid"
        library.server = address
        try await wait("server field is editing the sample address") {
            editing(row[0]) && row[0].currentEditor()?.string == address
        }
        try tab()
        try await wait("Tab moved from Server to Username", timeout: 2) { editing(row[1]) }
        try pressKey("v", code: 9, focusVideo: false, throughApplication: true)
        try await wait("typing changed only Username") { library.username == "v" && library.server == address }
        try await capture(window, "jellyfin-login-username")
        try tab()
        try await wait("Tab moved from Username to Password", timeout: 2) { editing(row[2]) }
        try await capture(window, "jellyfin-login-password")
        try tab(back: true)
        try await wait("Shift-Tab moved from Password to Username", timeout: 2) { editing(row[1]) }
        try tab(back: true)
        try await wait("Shift-Tab moved from Username to Server", timeout: 2) { editing(row[0]) }
        guard library.server == address, library.username == "v", !library.busy, library.problem == nil else {
            throw VerifyError("Tab changed sign-in data or submitted the form")
        }
        window.makeFirstResponder(host)
        library.simulateLoginFailureForVerification()
        library.server = "http://192.0.2.4:8096"
        try await wait("HTTP shows only Quick Connect and clears stale errors", timeout: 3) {
            fields().count == 1 && library.problem == nil
        }
        try await capture(window, "jellyfin-login-http")
        interactionChecks.append(["name": "jellyfin-http-pairing-only", "fields": fields().count])
        library.server = ""
        library.username = ""
        interactionChecks.append(["name": "jellyfin-sign-in-tab-order", "forward": 2, "backward": 2])
    }
}
