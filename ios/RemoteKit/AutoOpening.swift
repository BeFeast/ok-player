import Foundation
import Observation

/// Opens OK Player on the chosen Apple TV by itself, once after a person has opened this app. Everything later needs the
/// button: a connection that is lost, a return from Shortcuts, and whatever was cancelled or went wrong.
@MainActor @Observable
public final class AutoOpening {
    /// What there is to see of the chosen TV.
    public enum Sight: Equatable, Sendable {
        /// Nothing is known yet.
        case unsure
        /// It does not answer, and opening OK Player there may help.
        case closed
        /// It answers, or nothing may be opened without being asked.
        case settled
    }

    /// What decides, apart from the time.
    public struct Facts: Sendable {
        public var phase: LinkPhase
        /// The one that was chosen when the app was opened, and still is.
        public var isChosenTV: Bool
        public var isPrivate: Bool
        /// The viewer wants it, and nothing says that it cannot work.
        public var isAllowed: Bool
        /// It is being opened already, by the button.
        public var isOpening: Bool
        /// This phone is in the Wi-Fi network in which the TV was.
        public var isHome: Bool

        public init(phase: LinkPhase, isChosenTV: Bool, isPrivate: Bool, isAllowed: Bool, isOpening: Bool, isHome: Bool) {
            self.phase = phase
            self.isChosenTV = isChosenTV
            self.isPrivate = isPrivate
            self.isAllowed = isAllowed
            self.isOpening = isOpening
            self.isHome = isHome
        }

        public var sight: Sight {
            guard isChosenTV, !isPrivate, isAllowed, !isOpening else { return .settled }
            switch phase {
            case .connecting: return .unsure
            case .lost(let problem) where problem.mayBeClosed: return isHome ? .closed : .unsure
            case .lost, .connected, .needsPairing, .noPlayer: return .settled
            }
        }
    }

    public typealias Sleep = @Sendable (TimeInterval) async throws -> Void

    /// The TV may have been away when the app was left. It gets this time to answer before anything is said.
    static let first: TimeInterval = 2
    /// A TV that is lost later than this was not closed when the app was opened. Wi-Fi may take a moment too.
    static let patience: TimeInterval = 20
    /// So long the viewer can cancel.
    static let notice: TimeInterval = 3
    private static let step: TimeInterval = 0.25

    /// It was opened, or the viewer did not want it. The caller keeps the time.
    @ObservationIgnored public var onAttempt: () -> Void = {}
    /// "Opening OK Player on …" with Cancel is on the screen.
    public private(set) var isAnnounced = false
    @ObservationIgnored private var job: Task<Void, Never>?
    @ObservationIgnored private let sleep: Sleep
    /// The app has left the screen for Shortcuts.
    @ObservationIgnored private var isAway = false

    public init(sleep: @escaping Sleep = { try await Task.sleep(for: .seconds($0)) }) { self.sleep = sleep }

    public func leavesForShortcuts() { isAway = true }
    /// Shortcuts did not open.
    public func staysHere() { isAway = false }

    /// The app came to the front. A return from Shortcuts is not a person who opens it.
    public func appCameToFront(look: @escaping @MainActor () -> Sight, open: @escaping @MainActor () -> Void) {
        cancel()
        if isAway { isAway = false; return }
        job = Task { [weak self, sleep] in
            do { try await sleep(Self.first) } catch { return }
            var waited = Self.first
            while look() == .unsure {
                guard waited < Self.patience else { return }
                do { try await sleep(Self.step) } catch { return }
                waited += Self.step
            }
            guard !Task.isCancelled, look() == .closed else { return }
            self?.isAnnounced = true
            var shown: TimeInterval = 0
            while shown < Self.notice {
                do { try await sleep(Self.step) } catch { return }
                // It may answer meanwhile, or the viewer chooses something else.
                guard !Task.isCancelled else { return }
                guard look() == .closed else { self?.isAnnounced = false; return }
                shown += Self.step
            }
            self?.isAnnounced = false
            self?.onAttempt()
            open()
        }
    }

    /// The viewer's Cancel, or the app leaves the screen. The next time is when the app is opened again.
    public func cancel() {
        job?.cancel()
        job = nil
        guard isAnnounced else { return }
        isAnnounced = false
        onAttempt()
    }
}

/// What is known about each TV: whether the viewer wants it to open by itself, whether the shortcut works, and when it
/// was tried last.
@MainActor @Observable
public final class OpeningMemory {
    private var manual: Set<String>
    private var broken: [String: Date]
    /// Shortcuts after which OK Player has answered once. Before that the app does not leave the screen by itself.
    private var proven: Set<String>
    private var names: [String: String]
    /// The shortcut may have been made or mended meanwhile, and nobody has to press the button for that.
    static let brokenFor: TimeInterval = 86_400
    /// So long it is quiet after every attempt, by itself or by the button, whatever came of it.
    static let pause: TimeInterval = 600
    private var tried: [String: Date]
    @ObservationIgnored private let defaults: UserDefaults

    /// Another build of the app tries again at once.
    public init(defaults: UserDefaults = .standard, build: String) {
        self.defaults = defaults
        manual = Set(defaults.stringArray(forKey: "tvOpenedByHand") ?? [])
        proven = Set(defaults.stringArray(forKey: "tvShortcutWorked") ?? [])
        names = defaults.dictionary(forKey: "tvShortcutNames") as? [String: String] ?? [:]
        let isSameBuild = defaults.string(forKey: "tvShortcutFailedIn") == build
        let failed = isSameBuild ? defaults.dictionary(forKey: "tvShortcutFailed") as? [String: Date] ?? [:] : [:]
        broken = failed
        defaults.set(build, forKey: "tvShortcutFailedIn")
        defaults.set(failed, forKey: "tvShortcutFailed")
        tried = defaults.dictionary(forKey: "tvOpeningTried") as? [String: Date] ?? [:]
    }

    public func shortcutName(for id: String) -> String { names[id] ?? TVShortcut.defaultName }
    public func setShortcutName(_ name: String, for id: String) {
        names[id] = name
        defaults.set(names, forKey: "tvShortcutNames")
    }

    /// On until it is turned off.
    public func isWanted(_ id: String) -> Bool { !manual.contains(id) }
    public func want(_ wants: Bool, for id: String) {
        if wants { manual.remove(id) } else { manual.insert(id) }
        defaults.set(manual.sorted(), forKey: "tvOpenedByHand")
    }

    /// After a shortcut that did not work the app does not go to Shortcuts by itself for a day, or until the button has
    /// worked once.
    public func isBroken(_ id: String, at now: Date = Date()) -> Bool {
        broken[id].map { abs(now.timeIntervalSince($0)) < Self.brokenFor } ?? false
    }
    func shortcut(worked: Bool, for id: String, at now: Date = Date()) {
        broken[id] = worked ? nil : now
        defaults.set(broken, forKey: "tvShortcutFailed")
    }

    /// What came of the shortcut. Shortcuts says "success" although nothing opened on the TV, so only the player's own
    /// answer shows that the shortcut works.
    public enum Outcome: Sendable { case playerAnswered, playerSilent, shortcutFailed }
    public func note(_ outcome: Outcome, for id: String, at now: Date = Date()) {
        switch outcome {
        case .playerAnswered:
            shortcut(worked: true, for: id, at: now)
            proven.insert(id)
            defaults.set(proven.sorted(), forKey: "tvShortcutWorked")
        case .shortcutFailed: shortcut(worked: false, for: id, at: now)
        case .playerSilent: break
        }
    }

    public func attempted(_ id: String, at now: Date = Date()) {
        tried[id] = now
        defaults.set(tried, forKey: "tvOpeningTried")
    }

    /// OK Player has answered after it once, whatever came of it later.
    func shortcutHasWorked(_ id: String) -> Bool { proven.contains(id) }
    public func usesShortcutByItself(_ id: String, at now: Date = Date()) -> Bool { proven.contains(id) && !isBroken(id, at: now) }

    /// A new way was set up, and what came of the others before says nothing about it.
    public func startAnew(_ id: String) {
        tried[id] = nil
        defaults.set(tried, forKey: "tvOpeningTried")
    }

    /// `hasHomeOpener`: that way stays on the screen, and a shortcut that does not work says nothing about it.
    public func opensItself(_ id: String, hasHomeOpener: Bool, at now: Date = Date()) -> Bool {
        // A clock that was set back must not keep it quiet for long.
        let isResting = tried[id].map { abs(now.timeIntervalSince($0)) < Self.pause } ?? false
        return isWanted(id) && (hasHomeOpener || usesShortcutByItself(id, at: now)) && !isResting
    }
    public func forget(_ id: String) {
        want(true, for: id)
        shortcut(worked: true, for: id)
        startAnew(id)
        proven.remove(id)
        defaults.set(proven.sorted(), forKey: "tvShortcutWorked")
        names[id] = nil
        defaults.set(names, forKey: "tvShortcutNames")
    }
}

/// Whether a player that was met in a home network can be in the one this phone is in now.
public enum HomeNetwork {
    /// `own` and `mask` are those of the Wi-Fi. Nil without Wi-Fi.
    public static func holds(_ addresses: [PlayerAddress], own: String?, mask: String?) -> Bool {
        guard let own = own.flatMap(number), let mask = mask.flatMap(number), mask != 0 else { return false }
        return addresses.contains { $0.kind == "lan" && number($0.host).map { $0 & mask == own & mask } == true }
    }

    private static func number(_ text: String) -> UInt32? {
        let parts = text.split(separator: ".", omittingEmptySubsequences: false).compactMap { UInt8($0) }
        return parts.count == 4 ? parts.reduce(0) { $0 << 8 | UInt32($1) } : nil
    }
}
