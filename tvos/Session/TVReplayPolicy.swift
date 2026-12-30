import Foundation

enum TVReplayAccount {
    static func key(address: String, user: String) -> String {
        let input = address.trimmingCharacters(in: .whitespacesAndNewlines)
        let url = input.contains("://") ? input : "https://" + input
        guard var components = URLComponents(string: url), let host = components.host else {
            return input + "|" + user
        }
        components.host = host.lowercased()
        components.scheme = components.scheme?.lowercased()
        while components.path.hasSuffix("/") { components.path.removeLast() }
        if components.scheme == "https", components.port == 443 { components.port = nil }
        if components.scheme == "http", components.port == 80 { components.port = nil }
        return (components.string ?? input) + "|" + user
    }

    static func canonical(_ account: String) -> String {
        guard let split = account.firstIndex(of: "|") else { return account }
        return key(address: String(account[..<split]), user: String(account[account.index(after: split)...]))
    }
}

enum TVReplayPosition {
    static func resume(_ seconds: Double, duration: Double?) -> Double {
        guard seconds.isFinite, seconds >= 0 else { return 0 }
        if let duration, duration.isFinite, duration > 0,
           seconds >= max(duration * 0.95, duration - 30) { return 0 }
        return seconds
    }
}

enum TVReplayResume {
    struct BackgroundTime {
        private let awake = SuspendingClock.now
        private let elapsed = ContinuousClock.now

        func shouldPlay(wasPlaying: Bool) -> Bool {
            let elapsed = self.elapsed.duration(to: .now)
            let awake = self.awake.duration(to: .now)
            return TVReplayResume.shouldPlay(wasPlaying: wasPlaying, elapsed: elapsed, awake: awake)
        }
    }

    static func shouldPlay(wasPlaying: Bool, elapsed: Duration, awake: Duration) -> Bool {
        // Both clocks advance while the app is suspended with the device awake.
        // Only the continuous clock advances during system sleep.
        wasPlaying && elapsed - awake < .seconds(1)
    }
}
