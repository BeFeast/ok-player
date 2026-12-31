import UIKit

/// Time from the system for what is still on its way when the app leaves the screen: the place in the
/// film, and the word to the server that nobody watches it any more. Without it the app sleeps at once.
/// Each time that it leaves has its own, and gives it back when it is done or when it runs out.
@MainActor
final class TVLastErrand {
    private var time = UIBackgroundTaskIdentifier.invalid

    static func run(_ errand: @escaping @MainActor () async -> Void) {
        let last = TVLastErrand()
        last.time = UIApplication.shared.beginBackgroundTask(withName: "Video") { last.giveBack() }
        Task {
            await errand()
            last.giveBack()
        }
    }

    private func giveBack() {
        guard time != .invalid else { return }
        UIApplication.shared.endBackgroundTask(time)
        time = .invalid
    }
}
