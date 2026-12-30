import AVFoundation
import AVKit
import os
import Security
import SwiftUI

private struct ReplayConnectionSettings: Codable {
    let address: String
    let deviceToken: String

    enum CodingKeys: String, CodingKey {
        case address
        case deviceToken = "device_token"
    }

    private static func query(for account: String? = nil) -> [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "com.befeast.okplayer.tv.replay-library",
            kSecAttrSynchronizable as String: false,
        ]
        if let account { query[kSecAttrAccount as String] = account }
        return query
    }

    static var progressURL: URL? {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first?
            .appendingPathComponent("OKPlayerReplayPositions.json")
    }

    private struct Enrollment: Decodable {
        let account: String
        let connection: ReplayConnectionSettings
    }

    private static var grantURL: URL? {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first?
            .appendingPathComponent("OKPlayerReplayEnrollment.json")
    }

    /// Import a one-time grant delivered to the private app container.
    static func importGrant(for account: String) -> Self? {
        guard let url = grantURL, FileManager.default.fileExists(atPath: url.path) else { return nil }
        defer { try? FileManager.default.removeItem(at: url) }
        guard let values = try? url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey]),
              values.isRegularFile == true, values.isSymbolicLink != true,
              let size = values.fileSize, (1...16384).contains(size),
              let data = try? Data(contentsOf: url),
              let grant = try? JSONDecoder().decode(Enrollment.self, from: data),
              TVReplayAccount.canonical(grant.account) == account,
              grant.connection.save(for: account) else { return nil }
        return grant.connection
    }

    static func forget(for account: String? = nil) {
        SecItemDelete(query(for: account) as CFDictionary)
        if let url = grantURL { try? FileManager.default.removeItem(at: url) }
        if let url = progressURL { try? FileManager.default.removeItem(at: url) }
    }

    static func load(for account: String) -> Self? {
        var query = Self.query(for: account)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var value: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &value) == errSecSuccess,
              let data = value as? Data else { return nil }
        return try? JSONDecoder().decode(Self.self, from: data)
    }

    func save(for account: String) -> Bool {
        guard let data = try? JSONEncoder().encode(self) else { return false }
        let change: [String: Any] = [kSecValueData as String: data]
        let query = Self.query(for: account)
        let status = SecItemUpdate(query as CFDictionary, change as CFDictionary)
        if status == errSecItemNotFound {
            let item = query.merging(change) { _, new in new }
            return SecItemAdd(item as CFDictionary, nil) == errSecSuccess
        }
        return status == errSecSuccess
    }
}

final class AccountStore: TVStore {
    private let keychain = TVKeychain()
    private var hadAccount = false

    var source: TVGrantSource { keychain.source }

    func load() throws -> TVGrant? {
        let grant = try keychain.load()
        if grant != nil { hadAccount = true }
        return grant
    }

    func save(_ grant: TVGrant?) throws {
        try keychain.save(grant)
        if grant == nil && hadAccount { ReplayConnectionSettings.forget() }
        hadAccount = grant != nil
    }
}

private struct ReplayVideo: Codable, Identifiable {
    struct Metadata: Codable {
        let title: String?
        let channel: String?
    }

    let id: String
    let state: String
    let metadata: Metadata
    let positionMs: UInt64

    var playable: Bool { state == "ready" || state == "saved" }

    enum CodingKeys: String, CodingKey {
        case id, state, metadata
        case positionMs = "position_ms"
    }
}

private struct ReplayReply: Codable {
    var videos: [ReplayVideo]?
    var url: URL?
    var positionMs: UInt64?
    var durationMs: UInt64?
    var progressRevision: UInt64?

    enum CodingKeys: String, CodingKey {
        case videos, url
        case durationMs = "duration_ms"
        case progressRevision = "progress_revision"
        case positionMs = "position_ms"
    }
}

/// Calls serialize on the same worker as stream teardown and progress updates.
private final class ReplayConnection: @unchecked Sendable {
    private let worker = DispatchQueue(label: "OKPlayer.TV.ReplayLibrary")
    private var handle: OpaquePointer?

    deinit { if let handle { okp_replay_library_free(handle) } }

    func configure(_ settings: ReplayConnectionSettings) async -> Bool {
        var configuration = ["address": settings.address, "device_token": settings.deviceToken]
        if let url = ReplayConnectionSettings.progressURL {
            configuration["progress_path"] = url.path
        }
        guard let data = try? JSONSerialization.data(withJSONObject: configuration) else { return false }
        return await withCheckedContinuation { continuation in
            worker.async { [self] in
                if let handle { okp_replay_library_free(handle) }
                handle = String(decoding: data, as: UTF8.self).withCString(okp_replay_library_new)
                continuation.resume(returning: handle != nil)
            }
        }
    }

    func request(_ operation: String, id: String? = nil, position: Double? = nil) async -> ReplayReply? {
        await withCheckedContinuation { continuation in
            send(operation, id: id, position: position) { continuation.resume(returning: $0) }
        }
    }

    func send(
        _ operation: String, id: String? = nil, position: Double? = nil,
        reply: @escaping @Sendable (ReplayReply?) -> Void = { _ in }
    ) {
        var fields: [String: Any] = ["action": operation]
        if let id { fields["id"] = id }
        if let position, position.isFinite, (0...Double(Int32.max)).contains(position) {
            fields["position_ms"] = UInt64((position * 1000).rounded())
        }
        guard let data = try? JSONSerialization.data(withJSONObject: fields) else {
            reply(nil)
            return
        }
        worker.async { [self] in
            guard let handle,
                  let result = String(decoding: data, as: UTF8.self).withCString({
                      okp_replay_library_request(handle, $0)
                  }) else {
                reply(nil)
                return
            }
            defer { okp_string_free(result) }
            reply(try? JSONDecoder().decode(ReplayReply.self, from: Data(String(cString: result).utf8)))
        }
    }
}

@MainActor
struct TVReplayLibrary: View {
    private static let log = Logger(subsystem: "com.befeast.okplayer.tv", category: "ReplayPlayback")

    let account: String
    let close: () -> Void

    @Environment(\.scenePhase) private var phase
    @FocusState private var focusedVideo: String?
    @State private var lastPlayed: String?
    @State private var targetFocus: String?
    @State private var foreground = true
    @State private var openingEpoch: UInt64 = 0
    @State private var openingVideo: ReplayVideo?
    @State private var suspended: (video: ReplayVideo, seconds: Double?, wasPlaying: Bool)?
    @State private var backgroundTime: TVReplayResume.BackgroundTime?
    @State private var intendsToPlay = false
    @State private var connection = ReplayConnection()
    @State private var address = ""
    @State private var token = ""
    @State private var editingConnection = false
    @State private var videos: [ReplayVideo] = []
    @State private var problem: String?
    @State private var opening = false
    @State private var visible = false
    @State private var removing: ReplayVideo?
    @State private var active: ReplayVideo?
    @State private var player: AVPlayer?
    @State private var timeObserver: Any?
    @State private var pauseObserver: NSKeyValueObservation?
    @State private var failureObserver: NSKeyValueObservation?
    @State private var lastPosition: Double?

    static func enable(for account: String) -> Bool {
        ReplayConnectionSettings.importGrant(for: account) != nil
            || ReplayConnectionSettings.load(for: account) != nil
    }

    static func forget(for account: String? = nil) {
        ReplayConnectionSettings.forget(for: account)
    }

    var body: some View {
        Group {
            if let player {
                ReplayPlayer(player: player)
                    .ignoresSafeArea()
            } else if editingConnection {
                VStack(spacing: 20) {
                    TextField("HTTPS address", text: $address)
                        .textContentType(.URL)
                        .autocorrectionDisabled()
                        .systemLabel()
                    SecureField("Device token", text: $token)
                        .systemLabel()
                    Button("Connect") { Task { await connect() } }.systemLabel()
                    Button("Forget Connection", role: .destructive) {
                        Self.forget(for: account)
                        token = ""
                        close()
                    }.systemLabel()
                }
                .frame(maxWidth: 900)
            } else {
                ScrollViewReader { scroller in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 20) {
                            ForEach(videos) { video in
                                Button {
                                    Task { await play(video) }
                                } label: {
                                    VStack(alignment: .leading) {
                                        Text(video.metadata.title ?? "YouTube video")
                                        if let channel = video.metadata.channel {
                                            Text(channel).font(.caption)
                                        }
                                    }
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                }
                                .systemLabel()
                                .focused($focusedVideo, equals: video.id)
                                .onChange(of: targetFocus, initial: true) { _, target in
                                    guard target == video.id else { return }
                                    focusedVideo = video.id
                                    targetFocus = nil
                                }
                                .id(video.id)
                                .disabled(opening)
                                .contextMenu {
                                    if video.state == "ready" {
                                        Button("Save to YouTube Library") { Task { await change("save", video) } }
                                    }
                                    Button("Delete…", role: .destructive) { removing = video }
                                }
                            }
                            if videos.isEmpty && problem == nil { Text("No shared videos yet.") }
                        }
                    }
                    .onChange(of: videos.isEmpty, initial: true) { _, isEmpty in
                        guard !isEmpty else { return }
                        if let lastPlayed, videos.contains(where: { $0.id == lastPlayed }) {
                            targetFocus = lastPlayed
                            scroller.scrollTo(lastPlayed, anchor: .center)
                        } else {
                            targetFocus = videos.first?.id
                        }
                    }
                }
            }
            if let problem { Text(problem).font(.callout) }
            if player == nil {
                HStack {
                    Button("Back", action: close).systemLabel()
                    if !editingConnection {
                        Button("Refresh") { Task { await refresh() } }.systemLabel()
                        if suspended != nil {
                            Button("Resume Playback") { Task { await reopenSuspended() } }.systemLabel()
                        }
                        Button("Connection Settings") { editingConnection = true }.systemLabel()
                    }
                }
            }
        }
        .padding(.horizontal, player == nil ? 70 : 0)
        .padding(.vertical, player == nil ? 38 : 0)
        .task {
            if let settings = ReplayConnectionSettings.importGrant(for: account)
                ?? ReplayConnectionSettings.load(for: account),
                await connection.configure(settings) {
                address = settings.address
                await refresh()
            } else {
                editingConnection = true
            }
        }
        .onExitCommand {
            if let player { finish(player) } else { close() }
        }
        .onChange(of: phase) { _, phase in
            switch phase {
            case .background:
                foreground = false
                backgroundTime = TVReplayResume.BackgroundTime()
                openingEpoch &+= 1
                if let player, let active {
                    let position = player.currentTime().seconds
                    Self.log.debug("Background: player rate \(player.rate), playback intent \(intendsToPlay)")
                    suspended = (active, position.isFinite ? position : (lastPosition ?? 0), intendsToPlay)
                    finish(player)
                } else if let openingVideo, suspended == nil {
                    suspended = (openingVideo, nil, true)
                }
            case .active:
                foreground = true
                if let backgroundTime, let suspended {
                    let (elapsed, awake) = backgroundTime.durations()
                    let shouldPlay = TVReplayResume.shouldPlay(
                        wasPlaying: suspended.wasPlaying, elapsed: elapsed, awake: awake
                    )
                    Self.log.notice(
                        "Foreground replay: elapsed \(String(describing: elapsed), privacy: .public), awake \(String(describing: awake), privacy: .public), play \(shouldPlay, privacy: .public)"
                    )
                    self.suspended = (suspended.video, suspended.seconds, shouldPlay)
                }
                backgroundTime = nil
                Task { await reopenSuspended() }
            default: break
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: AVPlayer.rateDidChangeNotification)
            .compactMap { note -> (AVPlayer, AVPlayer.RateDidChangeReason, Float)? in
                guard let player = note.object as? AVPlayer,
                      let reason = note.userInfo?[AVPlayer.rateDidChangeReasonKey] as? String else { return nil }
                return (player, .init(rawValue: reason), player.rate)
            }
            .receive(on: DispatchQueue.main)) { change in
                let (player, reason, rate) = change
                guard self.player === player else { return }
                Self.log.debug("Rate change: \(reason.rawValue, privacy: .public), rate \(rate)")
                if phase == .active && reason == .setRateCalled {
                    intendsToPlay = rate != 0
                }
            }
        .onAppear { visible = true }
        .onDisappear {
            visible = false
            if let player { finish(player) }
        }
        .onReceive(NotificationCenter.default.publisher(for: .AVPlayerItemDidPlayToEndTime)) { note in
            if let player, let item = note.object as? AVPlayerItem, item === player.currentItem {
                finish(player, completed: true)
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: .AVPlayerItemFailedToPlayToEndTime)) { note in
            if let player, let item = note.object as? AVPlayerItem, item === player.currentItem {
                finish(player)
                problem = "Could not play the shared copy."
            }
        }
        .alert("Delete from the replay server?", isPresented: Binding(
            get: { removing != nil }, set: { if !$0 { removing = nil } }
        ), presenting: removing) { video in
            Button("Delete", role: .destructive) { Task { await change("delete", video) } }
            Button("Cancel", role: .cancel) {}
        } message: { _ in
            Text("The shared copy will be removed for every device.")
        }
    }

    private func connect() async {
        let settings = ReplayConnectionSettings(address: address.trimmingCharacters(in: .whitespacesAndNewlines),
                                                deviceToken: token)
        guard await connection.configure(settings), await refresh(), settings.save(for: account) else {
            problem = "Could not connect. Check the address and device token."
            return
        }
        token = ""
        editingConnection = false
    }

    @discardableResult
    private func refresh() async -> Bool {
        guard let reply = await connection.request("list"), let videos = reply.videos else {
            problem = "The replay server is unavailable."
            self.videos = []
            return false
        }
        problem = nil
        self.videos = videos.filter(\.playable)
        return true
    }

    private func change(_ action: String, _ video: ReplayVideo) async {
        guard await connection.request(action, id: video.id) != nil else {
            problem = "The replay server could not update this copy."
            return
        }
        await refresh()
    }

    private func reopenSuspended() async {
        guard let suspended else { return }
        Self.log.debug("Reopening shared playback: play \(suspended.wasPlaying)")
        await play(suspended.video, resumeAfterSleep: suspended.seconds, shouldPlay: suspended.wasPlaying)
    }

    private func play(_ video: ReplayVideo, resumeAfterSleep: Double? = nil, shouldPlay: Bool = true) async {
        guard foreground, !opening, player == nil else { return }
        opening = true
        openingVideo = video
        let epoch = openingEpoch
        defer {
            opening = false
            openingVideo = nil
            if epoch != openingEpoch && foreground && visible {
                Task { await reopenSuspended() }
            }
        }
        guard let reply = await connection.request("open", id: video.id), let url = reply.url else {
            problem = "Could not open the shared copy."
            return
        }
        guard visible, foreground, epoch == openingEpoch else {
            connection.send("close")
            return
        }
        problem = nil
        let player = AVPlayer(url: url)
        let remotePosition = Double(reply.positionMs ?? video.positionMs) / 1000
        var duration = reply.durationMs.map { Double($0) / 1000 }
        let start = reply.progressRevision == nil ? (resumeAfterSleep ?? remotePosition) : remotePosition
        if duration == nil, start > 0, let item = player.currentItem,
           let measured = try? await item.asset.load(.duration) {
            duration = measured.seconds
        }
        guard visible, foreground, epoch == openingEpoch else {
            connection.send("close")
            return
        }
        let audio = AVAudioSession.sharedInstance()
        do {
            try audio.setCategory(.playback, mode: .moviePlayback)
            try audio.setActive(true)
        } catch {
            connection.send("close")
            problem = "Could not start audio playback."
            return
        }
        let seconds = TVReplayPosition.resume(start, duration: duration)
        if seconds > 0 {
            player.seek(to: CMTime(seconds: seconds, preferredTimescale: 1000),
                        toleranceBefore: .zero, toleranceAfter: .zero) { _ in }
        }
        lastPosition = seconds
        active = video
        lastPlayed = video.id
        intendsToPlay = shouldPlay
        self.player = player
        suspended = nil
        timeObserver = player.addPeriodicTimeObserver(forInterval: CMTime(seconds: 5, preferredTimescale: 1),
                                                      queue: .main) { time in
            Task { @MainActor in
                guard self.player === player, player.timeControlStatus == .playing else { return }
                recordProgress(player: player, seconds: time.seconds)
            }
        }
        pauseObserver = player.observe(\.timeControlStatus, options: [.new]) { observed, _ in
            if observed.timeControlStatus == .paused {
                Task { @MainActor in
                    guard self.player === observed, observed.timeControlStatus == .paused else { return }
                    recordProgress(player: observed, seconds: observed.currentTime().seconds)
                }
            }
        }
        failureObserver = player.currentItem?.observe(\.status, options: [.initial, .new]) { item, _ in
            if item.status == .failed {
                Task { @MainActor in
                    guard self.player === player else { return }
                    finish(player)
                    problem = "Could not play the shared copy."
                }
            }
        }
        if shouldPlay { player.play() }
    }

    private func recordProgress(player: AVPlayer, seconds: Double) {
        guard player.currentItem?.status == .readyToPlay, let active, seconds.isFinite,
              seconds > 0, lastPosition != seconds else { return }
        lastPosition = seconds
        connection.send("progress", id: active.id, position: seconds)
    }

    private func finish(_ player: AVPlayer, completed: Bool = false) {
        if let timeObserver { player.removeTimeObserver(timeObserver) }
        timeObserver = nil
        pauseObserver = nil
        failureObserver = nil
        if completed, let active {
            connection.send("progress", id: active.id, position: 0)
        } else {
            recordProgress(player: player, seconds: player.currentTime().seconds)
        }
        lastPosition = nil
        connection.send("close")
        player.pause()
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
        self.player = nil
        active = nil
    }
}

private struct ReplayPlayer: UIViewControllerRepresentable {
    let player: AVPlayer

    func makeUIViewController(context: Context) -> AVPlayerViewController {
        let controller = AVPlayerViewController()
        controller.player = player
        return controller
    }

    func updateUIViewController(_ controller: AVPlayerViewController, context: Context) {
        controller.player = player
    }
}
