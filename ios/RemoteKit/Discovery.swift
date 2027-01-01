import Foundation
import Observation

public struct DiscoveredPlayer: Hashable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var platform: String
    public var endpoint: PlayerEndpoint

    public init(id: String, name: String, platform: String = "", endpoint: PlayerEndpoint) {
        self.id = id
        self.name = name
        self.platform = platform
        self.endpoint = endpoint
    }

    /// Reads one advertisement. Without an id it cannot be matched with a paired player, so it is left out.
    init?(service name: String, type: String, domain: String, txt: [String: String]) {
        guard let id = txt["id"], !id.isEmpty else { return nil }
        self.init(id: id, name: name, platform: txt["platform"] ?? "", endpoint: .service(name: name, type: type, domain: domain))
    }
}

/// What a search of the network reports.
public enum BrowseEvent: Equatable, Sendable {
    case ready
    /// Everything that is there now, not only what is new.
    case found([DiscoveredPlayer])
    /// The user did not allow Local Network, or has not answered yet.
    case denied
    case failed
}

/// One search of the network. It reports until it is cancelled.
@MainActor public protocol PlayerBrowser: AnyObject {
    func start(_ report: @escaping @MainActor (BrowseEvent) -> Void)
    func cancel()
}

/// The players that announce themselves. It goes on by itself until it is stopped: a search that failed,
/// was not allowed, or finds nothing gives way to a new one.
@MainActor @Observable
public final class PlayerDiscovery {
    public typealias Sleep = @Sendable (TimeInterval) async throws -> Void
    public enum Status: Equatable, Sendable { case stopped, searching, denied, failed }

    /// A search that failed is tried again after this time. One that was denied too, because the user may
    /// allow it while the app is open.
    static let retry: TimeInterval = 3
    /// So long a new search may take to find again what the one before had found.
    static let settle: TimeInterval = 3
    /// A search can stay silent for good, for example after the phone has changed its network.
    static let silence: TimeInterval = 10

    public private(set) var players: [DiscoveredPlayer] = []
    public private(set) var status = Status.stopped
    @ObservationIgnored public var onChange: () -> Void = {}
    @ObservationIgnored private let make: @MainActor () -> PlayerBrowser
    @ObservationIgnored private let sleep: Sleep
    @ObservationIgnored private var browser: PlayerBrowser?
    @ObservationIgnored private var timer: Task<Void, Never>?

    public init(sleep: @escaping Sleep = { try await Task.sleep(for: .seconds($0)) }, browser: @escaping @MainActor () -> PlayerBrowser) {
        self.sleep = sleep
        make = browser
    }

    public func start() {
        guard browser == nil else { return }
        status = .searching
        search()
    }

    public func stop() {
        timer?.cancel()
        timer = nil
        browser?.cancel()
        browser = nil
        status = .stopped
    }

    /// The status stays until the new search has something to say.
    private func search() {
        browser?.cancel()
        let browser = make()
        self.browser = browser
        settleDown()
        browser.start { [weak self, weak browser] event in
            guard let self, let browser, self.browser === browser else { return }
            self.handle(event)
        }
    }

    private func handle(_ event: BrowseEvent) {
        switch event {
        case .ready:
            let wasSearching = status == .searching
            status = .searching
            // It came back by itself. The new search that was planned is not needed.
            if !wasSearching { settleDown() }
        case .found(let found):
            var seen = Set<String>()
            players = found.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
                .filter { seen.insert($0.id).inserted }
            status = .searching
            if players.isEmpty { after(Self.silence) { $0.search() } } else { timer?.cancel() }
        case .denied, .failed:
            status = event == .denied ? .denied : .failed
            players = []
            after(Self.retry) { $0.search() }
        }
        onChange()
    }

    /// Without an answer, what the search before had found is gone: the player was closed while this app was away.
    private func settleDown() {
        after(Self.settle) {
            if !$0.players.isEmpty {
                $0.players = []
                $0.onChange()
            }
            $0.after(Self.silence - Self.settle) { $0.search() }
        }
    }

    private func after(_ seconds: TimeInterval, _ work: @escaping @MainActor (PlayerDiscovery) -> Void) {
        timer?.cancel()
        timer = Task { [weak self, sleep] in
            try? await sleep(seconds)
            guard !Task.isCancelled, let self else { return }
            work(self)
        }
    }
}
