import AppKit
import Combine
import SwiftUI

/// Delivery is synchronous so the window can fall back to unified search when
/// the current page has no enabled field (for example, a movie detail card).
final class BrowserFindRequest {
    let destination: BrowserDestination
    let window: NSWindow
    var handled = false

    init(destination: BrowserDestination, window: NSWindow) {
        self.destination = destination
        self.window = window
    }
}

private enum BrowserFindKey: EnvironmentKey {
    static let defaultValue = Empty<BrowserFindRequest, Never>().eraseToAnyPublisher()
}

extension EnvironmentValues {
    var browserFindRequests: AnyPublisher<BrowserFindRequest, Never> {
        get { self[BrowserFindKey.self] }
        set { self[BrowserFindKey.self] = newValue }
    }
}

private struct BrowserFindTarget: ViewModifier {
    let destination: BrowserDestination
    let focus: FocusState<Bool>.Binding?
    @FocusState private var localFocus: Bool
    @Environment(\.browserFindRequests) private var requests
    @Environment(\.isEnabled) private var enabled

    func body(content: Content) -> some View {
        let target = focus ?? $localFocus
        content.focused(target).onReceive(requests) { request in
            // Inactive grids remain mounted to preserve scrolling and selection.
            guard enabled, destination == request.destination, !request.handled else { return }
            request.handled = true
            if target.wrappedValue, let editor = request.window.firstResponder as? NSTextView {
                editor.selectAll(nil)
            } else {
                target.wrappedValue = true
            }
        }
    }
}

extension View {
    func browserFindTarget(_ destination: BrowserDestination, focus: FocusState<Bool>.Binding? = nil) -> some View {
        modifier(BrowserFindTarget(destination: destination, focus: focus))
    }
}
