import CryptoKit
import Observation
import SwiftUI
import UIKit

/// A separate key window lets the countdown own Menu and Select without replacing
/// the video controller, its contextual actions, or the library's focus scope.
@MainActor
final class TVUpdateController {
    #if OKP_UPDATE_TEST && targetEnvironment(simulator)
    private let box = TVUpdateMailbox(
        directory: URL.cachesDirectory.appendingPathComponent("Update", isDirectory: true)
            .appendingPathComponent(ProcessInfo.processInfo.environment["OKP_UPDATE_SUITE"] ?? "UpdateTests"),
        defaults: UserDefaults(suiteName: ProcessInfo.processInfo.environment["OKP_UPDATE_SUITE"] ?? "UpdateTests") ?? .standard,
        installed: Int(ProcessInfo.processInfo.environment["OKP_UPDATE_BUILD"] ?? "") ?? 0)
    #else
    private let box = TVUpdateMailbox(
        directory: URL.cachesDirectory.appendingPathComponent("Update", isDirectory: true),
        defaults: .standard,
        installed: Int(Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "") ?? 0)
    #endif
    private var pending: TVUpdateRequest?

    /// Revoke permission before tvOS can suspend the polling task.
    func resignActive() {
        guard let request = pending else { return }
        pending = nil
        try? box.save(nil)
        try? box.answer(request, .expired, at: now)
        hide()
    }

    private var window: UIWindow?
    private weak var previous: UIWindow?
    private var worker: Task<Void, Never>?
    private let display = TVUpdateDisplay()
    private var now: Int { Int(Date().timeIntervalSince1970) }
    private var active: Bool { UIApplication.shared.applicationState == .active }

    func start(_ session: TVSession, household: TVHousehold) {
        guard worker == nil, box.installed > 0 else { return }
        let place = box.take()
        try? box.create()
        #if OKP_UPDATE_TEST && targetEnvironment(simulator)
        updateTrace("start build=\(box.installed) place=\(place != nil) signedIn=\(session.user != nil) opens=\(session.opens)")
        #endif
        worker = Task {
            if let place { await restore(place, session: session, household: household) }
            while !Task.isCancelled {
                if active, !session.asleep, !(session.privateSession && session.presentation != nil),
                   let request = try? box.next(at: now) {
                    do { try await offer(request, session: session) }
                    catch {
                        try? box.answer(request, .failed, at: now)
                    }
                }
                try? await Task.sleep(for: .seconds(2))
            }
        }
    }

    private func show() throws {
        guard let scene = UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene })
            .first(where: { $0.activationState == .foregroundActive }),
              let key = scene.windows.first(where: \.isKeyWindow) else { throw TVFailure.storage }
        previous = key
        #if os(tvOS)
        let panel = TVUpdateWindow(windowScene: scene)
        panel.onMenu = { [display] in display.cancel() }
        #else
        let panel = UIWindow(windowScene: scene)
        #endif
        panel.windowLevel = .alert + 1
        let controller = UIHostingController(rootView: TVUpdatePanel(display: display))
        controller.view.backgroundColor = .clear
        panel.rootViewController = controller
        window = panel
        panel.makeKeyAndVisible()
    }

    private func hide() {
        window?.isHidden = true
        window = nil
        previous?.makeKey()
        previous = nil
    }

    private func offer(_ request: TVUpdateRequest, session: TVSession) async throws {
        let opened = session.opens
        let policy = session.policies
        display.cancelled = false
        display.seconds = 15
        try show()
        pending = request
        defer {
            pending = nil
            hide()
        }
        try box.answer(request, .shown, at: now)
        let deadline = ContinuousClock.now + .seconds(15)
        while true {
            guard pending == request else { return }
            if session.privateSession && session.presentation != nil { return }
            if display.cancelled {
                try box.answer(request, .cancelled, at: now)
                return
            }
            guard active, !session.asleep, session.opens == opened, session.policies == policy,
                  request.valid(at: now, installed: box.installed), box.request() == request else {
                try box.answer(request, .expired, at: now)
                return
            }
            let remaining = ContinuousClock.now.duration(to: deadline)
            if remaining <= .zero { break }
            display.seconds = min(15, Int(remaining.components.seconds) + 1)
            try await Task.sleep(for: .milliseconds(100))
        }
        display.seconds = 0
        let state = session.standing
        let playing = state.status == .playing
        guard session.presentation == nil ||
                ((playing || state.status == .paused) && session.opening.picture != nil &&
                 session.playback.phase != .loading && session.transport?.seeking == false) else {
            try box.answer(request, .expired, at: now)
            return
        }
        var resumeOnFailure = false
        defer {
            if resumeOnFailure, pending == request, session.opens == opened, active, !session.asleep { _ = session.pause(false) }
        }
        if let video = session.presentation {
            guard session.pause(true) else { throw TVFailure.storage }
            resumeOnFailure = playing
            session.rememberPlace(video)
            session.keepPlace(playing: false)
            await session.placeIsKept()
        }
        guard pending == request, active, !session.asleep, session.opens == opened, session.policies == policy,
              session.standing.item == state.item,
              session.presentation == nil || (!session.privateSession && session.standing.status == .paused &&
                  session.transport?.seeking == false && session.opening.picture != nil &&
                  session.playback.phase != .loading && abs(session.standing.position - state.position) < 1),
              box.request() == request, request.valid(at: now, installed: box.installed) else {
            try box.answer(request, .expired, at: now)
            return
        }
        let stamp = now
        var place: TVUpdatePlace?
        if let item = state.item, !session.privateSession {
            guard let account = accountKey(session), let revision = session.fileRevision,
                  session.place.isFinite, session.place >= 0 else { throw TVFailure.storage }
            place = TVUpdatePlace(id: request.id, build: request.build, at: stamp,
                                  account: account, item: item, revision: revision, position: session.place,
                                  user: session.users?.currentID == session.users?.primaryID ? nil : session.users?.currentID,
                                  tracks: session.presentation.flatMap(session.keptTracks))
        }
        try box.save(place)
        defer { try? box.save(nil) }
        try box.answer(request, .go, at: stamp, playing: playing && place != nil)
        // The installer terminates this process. If it never does, invalidate
        // permission and release the original player rather than strand the viewer.
        while pending == request, now < stamp + 30, active, session.opens == opened, box.request() == request {
            try await Task.sleep(for: .milliseconds(200))
        }
        try box.answer(request, .expired, at: now)
    }

    private func accountKey(_ session: TVSession) -> String? {
        guard let user = session.user else { return nil }
        let identity = Data((session.address + "\u{0}" + user).utf8)
        return Data(SHA256.hash(data: identity)).base64EncodedString()
    }

    private func restore(_ place: TVUpdatePlace, session: TVSession, household: TVHousehold) async {
        let process = ProcessInfo.processInfo
        let launch = process.environment["OKP_UPDATE_ID"].flatMap { UUID(uuidString: $0) }
        #if OKP_UPDATE_TEST && targetEnvironment(simulator)
        updateTrace("restore active=\(active) id=\(launch == place.id) build=\(box.installed == place.build) account=\(accountKey(session) == place.account) age=\(now - place.at) asleep=\(session.asleep)")
        #endif
        guard place.at > 0, launch == place.id, box.installed == place.build else { return }
        if let user = place.user { await household.comesBack(user) }
        let mayPlay = process.arguments.contains("--play-on=\(place.at)")
        await session.restoreUpdate(item: place.item, position: place.position, tracks: place.tracks, wanted: {
            okp_update_fresh(UInt64(place.at))
        }, active: { self.active }, sameAccount: {
            guard let account = self.accountKey(session) else { return false }
            return place.matches(launch: launch, installed: self.box.installed, account: account)
        }) { revision, at, duration in
            #if OKP_UPDATE_TEST && targetEnvironment(simulator)
            updateTrace("picture playOn=\(mayPlay) sameFile=\(place.revision == revision) from=\(place.position) at=\(at)")
            #endif
            return mayPlay && okp_update_play_on(UInt64(place.at), place.revision, revision,
                                          place.position, at, duration)
        }
    }
}

#if os(tvOS)
/// Menu must not reach the system during the switch from Cancel to the spinner,
/// even for the instant in which the focus engine has no destination.
private final class TVUpdateWindow: UIWindow {
    var onMenu: (() -> Void)?

    override func sendEvent(_ event: UIEvent) {
        if let presses = event as? UIPressesEvent,
           let menu = presses.allPresses.first(where: { $0.type == .menu }) {
            if menu.phase == .ended { onMenu?() }
            return
        }
        super.sendEvent(event)
    }
}
#endif

@MainActor @Observable
private final class TVUpdateDisplay {
    var seconds = 15
    var cancelled = false
    func cancel() { if seconds > 0 { cancelled = true } }
}

private struct TVUpdatePanel: View {
    let display: TVUpdateDisplay
    @FocusState private var focused: Bool

    var body: some View {
        ZStack {
            Color.black.opacity(0.35).ignoresSafeArea()
            VStack(spacing: 32) {
                if display.seconds > 0 {
                    Text("Updating in \(display.seconds) s").monospacedDigit().font(.headline)
                    Button("Cancel") { display.cancel() }
                        .focused($focused)
                        .onAppear { focused = true }
                } else {
                    ProgressView("Updating…")
                        #if os(tvOS)
                        .focusable()
                        .focused($focused)
                        .onAppear { focused = true }
                        #endif
                }
            }
            .padding(48)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 26))
        }
        .preferredColorScheme(.dark)
        #if os(tvOS)
        .onExitCommand { display.cancel() }
        #endif
    }
}

#if OKP_UPDATE_TEST && targetEnvironment(simulator)
/// Synthetic test sessions only. Never log account data, item IDs or URLs.
func updateTrace(_ line: String) {
    let info = ProcessInfo.processInfo
    guard let suite = info.environment["OKP_UPDATE_SUITE"] else { return }
    let folder = URL.cachesDirectory.appendingPathComponent("Update").appendingPathComponent(suite)
    try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    let file = folder.appendingPathComponent("trace-\(Date().timeIntervalSince1970)-\(UUID())")
    try? "pid=\(info.processIdentifier) \(line)".write(to: file, atomically: true, encoding: .utf8)
}
#endif
