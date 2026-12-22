import Foundation
import IOKit.ps

/// Tells when work that can wait should start or stop.
final class PowerWatch {
    /// Plugged in, cool and not saving power.
    static var plentiful: Bool {
        let info = ProcessInfo.processInfo
        let source = IOPSGetProvidingPowerSourceType(nil)?.takeUnretainedValue() as String?
        return allows(source: source, saving: info.isLowPowerModeEnabled, heat: info.thermalState)
    }

    static func allows(source: String?, saving: Bool, heat: ProcessInfo.ThermalState) -> Bool {
        source == kIOPMACPowerKey && !saving && (heat == .nominal || heat == .fair)
    }

    private let changed: () -> Void
    private var source: CFRunLoopSource?
    private var observers: [NSObjectProtocol] = []

    /// Calls back on the main thread.
    init(_ changed: @escaping () -> Void) {
        self.changed = changed
        let context = Unmanaged.passUnretained(self).toOpaque()
        source = IOPSNotificationCreateRunLoopSource({ context in
            guard let context else { return }
            Unmanaged<PowerWatch>.fromOpaque(context).takeUnretainedValue().changed()
        }, context)?.takeRetainedValue()
        if let source { CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes) }
        for name in [Notification.Name.NSProcessInfoPowerStateDidChange, ProcessInfo.thermalStateDidChangeNotification] {
            observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                self?.changed()
            })
        }
    }

    deinit {
        if let source { CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes) }
        observers.forEach(NotificationCenter.default.removeObserver)
    }
}
