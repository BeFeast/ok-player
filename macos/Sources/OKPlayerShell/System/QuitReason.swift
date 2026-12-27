import AppKit

/// Who ends the app: the viewer, or the Mac on its way to log out, restart or shut down.
struct QuitReason {
    private var systemAsked = false
    private var powerOff: Date?
    /// After this time an announced log out is taken for a cancelled one.
    static let patience: TimeInterval = 600

    /// The Mac announces a log out, restart or shut down. It can still be cancelled.
    mutating func powerOffAnnounced(at now: Date = Date()) { powerOff = now }

    /// Every time the app is asked to end. While one request `waits`, a second one may
    /// come from the Mac, and that one counts.
    mutating func asked(by event: NSAppleEventDescriptor?, waits: Bool) {
        systemAsked = Self.isSystem(event) || waits && systemAsked
    }

    func isOrdinary(at now: Date = Date()) -> Bool {
        !systemAsked && powerOff.map { now.timeIntervalSince($0) > Self.patience } ?? true
    }

    /// The quit event of a log out, restart or shut down says why. ⌘Q and the Dock say
    /// nothing, and «quit all» is an ordinary quit.
    static func isSystem(_ event: NSAppleEventDescriptor?) -> Bool {
        guard let event, event.eventClass == kCoreEventClass, event.eventID == kAEQuitApplication else { return false }
        let reason = event.attributeDescriptor(forKeyword: kAEQuitReason) ?? event.paramDescriptor(forKeyword: kAEQuitReason)
        guard let reason else { return false }
        return ![reason.typeCodeValue, reason.enumCodeValue].contains(kAEQuitAll)
    }
}
