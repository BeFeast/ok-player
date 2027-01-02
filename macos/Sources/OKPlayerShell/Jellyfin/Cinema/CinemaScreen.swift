import AppKit
import SwiftUI

/// A picture that fills its place, cut more at the bottom than at the top: faces are in the upper half.
struct CinemaFrame: View {
    let picture: CinemaPicture

    var body: some View {
        GeometryReader { space in
            let width = max(space.size.width, space.size.height * picture.aspect)
            let height = width / max(picture.aspect, 0.01)
            Image(decorative: picture.image, scale: 1).resizable().interpolation(.high)
                .frame(width: width, height: height)
                .offset(x: (space.size.width - width) / 2, y: (space.size.height - height) * 0.28)
        }
        .clipped()
    }
}

/// Without a picture the screen is a title card.
struct CinemaTitleCard: View {
    let title: String
    var size: CGFloat = 34

    var body: some View {
        ZStack {
            Color(red: 0.094, green: 0.094, blue: 0.094)
            Text(title).font(.system(size: size, weight: .medium)).tracking(-0.4)
                .foregroundStyle(Color(red: 0.95, green: 0.93, blue: 0.89))
                .multilineTextAlignment(.center).lineLimit(4).minimumScaleFactor(0.5).padding(size * 0.5)
        }
    }
}

/// What the screen shows.
struct CinemaSubject: Equatable {
    let id, title: String
}

/// The room: the walls, the light under the screen, the screen, and what rolls beside or under it.
struct CinemaRoom<Caption: View, List: View, Details: View>: View {
    let cinema: CinemaModel
    let page: CinemaLayout.Page
    let size: CGSize
    let subject: CinemaSubject?
    /// The screen goes to the corner when the viewer rolls through what is under it.
    let folds: Bool
    let open: () -> Void
    @ViewBuilder let caption: (CinemaLayout) -> Caption
    @ViewBuilder let list: (CinemaLayout) -> List
    @ViewBuilder let details: (CinemaLayout) -> Details

    private struct Face: Equatable {
        let id, title: String
        let picture: CinemaPicture?
        static func == (left: Face, right: Face) -> Bool {
            left.id == right.id && (left.picture == nil) == (right.picture == nil)
        }
    }

    @State private var face: Face?
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var still

    /// The last picture stays until the next one is ready.
    private var turn: String {
        guard let subject else { return "" }
        return subject.id + (cinema.pictures[subject.id] != nil ? "+" : cinema.bare.contains(subject.id) ? "-" : "")
    }

    var body: some View {
        let layout = CinemaLayout(size: size, page: page, aspect: face?.picture?.aspect ?? 16 / 9,
                                  folded: folds && cinema.folded)
        let screen = layout.screen
        ZStack(alignment: .topLeading) {
            Color.clear
            if let spill = face?.picture?.spill, layout.style == .under || layout.details != nil && !layout.tall {
                Image(decorative: spill, scale: 1).resizable().interpolation(.high)
                    .frame(width: min(size.width, screen.width + 2 * CinemaLayout.inset), height: min(260, screen.height * 0.6))
                    .mask {
                        LinearGradient(colors: [.black, .clear], startPoint: .top, endPoint: .bottom)
                            .mask(LinearGradient(stops: [.init(color: .clear, location: 0), .init(color: .black, location: 0.05),
                                                         .init(color: .black, location: 0.95), .init(color: .clear, location: 1)],
                                                 startPoint: .leading, endPoint: .trailing))
                    }
                    .opacity(scheme == .dark ? 0.34 : 0.2)
                    .offset(x: max(0, screen.minX - CinemaLayout.inset), y: screen.maxY)
                    .allowsHitTesting(false).accessibilityHidden(true)
                    .id(face?.id).transition(.opacity)
            }
            list(layout)
                .frame(width: layout.list.width, height: layout.list.height, alignment: .top)
                .offset(x: layout.list.minX, y: layout.list.minY)
                .animation(still ? nil : .timingCurve(0.22, 1, 0.36, 1, duration: 0.42), value: cinema.folded)
            if let place = layout.details {
                details(layout)
                    .frame(width: place.width, height: place.height, alignment: .topLeading)
                    .offset(x: place.minX, y: place.minY)
            } else {
                caption(layout)
                    .frame(width: layout.caption.width, height: layout.caption.height, alignment: .topLeading)
                    .offset(x: layout.caption.minX, y: layout.caption.minY)
            }
            Button(action: open) {
                ZStack {
                    Color(red: 0.04, green: 0.04, blue: 0.04)
                    if let face {
                        Group {
                            if let picture = face.picture { CinemaFrame(picture: picture) }
                            else { CinemaTitleCard(title: face.title) }
                        }
                        .id(face.id).transition(.opacity)
                    }
                }
                .frame(width: screen.width, height: screen.height).clipped().contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .historyBounds("cinema.screen")
            .accessibilityLabel(subject?.title ?? "Library")
            .offset(x: screen.minX, y: screen.minY)
            .animation(still ? nil : .timingCurve(0.22, 1, 0.36, 1, duration: 0.48), value: layout)
            if folds {
                CinemaWheel(cinema: cinema).frame(width: size.width, height: size.height).allowsHitTesting(false)
            }
        }
        .frame(width: size.width, height: size.height, alignment: .topLeading)
        .clipped()
        .onChange(of: subject?.id, initial: true) { _, id in if let id { cinema.show(id) } }
        .onChange(of: turn, initial: true) { _, _ in turnFace() }
        .onChange(of: page, initial: true) { _, page in
            cinema.depth = page == .overview ? .overview : page == .library ? .library : .title
            cinema.folded = false
        }
    }

    private func turnFace() {
        guard let subject else { face = nil; cinema.light = .dim; return }
        let picture = cinema.pictures[subject.id]
        guard picture != nil || cinema.bare.contains(subject.id) else { return }
        let next = Face(id: subject.id, title: subject.title, picture: picture)
        if face == nil || still { face = next }
        else { withAnimation(.linear(duration: 0.28)) { face = next } }
        cinema.light = picture?.light ?? CinemaLight.dim
    }
}

/// Hears the wheel over the room. The first turn down sends the screen to its corner, and a turn up from
/// the beginning of the list brings it back.
private struct CinemaWheel: NSViewRepresentable {
    let cinema: CinemaModel

    func makeNSView(context: Context) -> Listener { Listener(cinema) }
    func updateNSView(_ view: Listener, context: Context) { view.cinema = cinema }

    final class Listener: NSView {
        var cinema: CinemaModel
        private var monitor: Any?
        private var quiet: TimeInterval = 0

        init(_ cinema: CinemaModel) {
            self.cinema = cinema
            super.init(frame: .zero)
        }
        required init?(coder: NSCoder) { fatalError("Use init(_:)") }

        override func hitTest(_ point: NSPoint) -> NSView? { nil }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = window == nil ? nil : NSEvent.addLocalMonitorForEvents(matching: .scrollWheel) { [weak self] event in
                self?.takes(event) == true ? nil : event
            }
        }

        deinit { if let monitor { NSEvent.removeMonitor(monitor) } }

        private func takes(_ event: NSEvent) -> Bool {
            guard event.window === window, !isHiddenOrHasHiddenAncestor,
                  bounds.contains(convert(event.locationInWindow, from: nil)) else { return false }
            let turn = event.scrollingDeltaY
            if event.timestamp < quiet { return true }
            guard abs(turn) > abs(event.scrollingDeltaX) else { return false }
            let down = turn < 0
            guard down ? !cinema.folded : cinema.folded && cinema.rollTop >= -1 else { return false }
            cinema.folded = down
            quiet = event.timestamp + 0.35
            return true
        }
    }
}

/// Where the list stands, for the wheel.
struct CinemaRollTop: PreferenceKey {
    static var defaultValue: CGFloat { 0 }
    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) { value += nextValue() }
}

/// A scroll view under the screen. Its content says how far it has gone.
struct CinemaRoll<Content: View>: View {
    let cinema: CinemaModel
    @ViewBuilder let content: () -> Content

    var body: some View {
        ScrollView {
            content()
                .background {
                    GeometryReader { space in
                        Color.clear.preference(key: CinemaRollTop.self,
                                               value: space.frame(in: .named("cinema.roll")).minY)
                    }
                }
        }
        .coordinateSpace(name: "cinema.roll")
        .onPreferenceChange(CinemaRollTop.self) { [cinema] top in cinema.rollTop = top }
    }
}

/// Words for lengths and the clock.
enum CinemaText {
    static func span(_ seconds: Double) -> String? {
        guard seconds.isFinite, seconds > 0 else { return nil }
        let minutes = Int((seconds / 60).rounded())
        if minutes < 1 { return "Under a minute" }
        if minutes < 60 { return "\(minutes) min" }
        return minutes % 60 == 0 ? "\(minutes / 60) h" : "\(minutes / 60) h \(minutes % 60) min"
    }

    static func end(after seconds: Double, from now: Date) -> String {
        now.addingTimeInterval(seconds).formatted(date: .omitted, time: .shortened)
    }
}

/// The buttons of the room are plates and not pills.
struct CinemaPlate: ViewModifier {
    var primary = false
    @Environment(\.colorScheme) private var scheme
    @State private var hovering = false

    func body(content: Content) -> some View {
        let dark = scheme == .dark
        content.font(.system(size: primary ? 15 : 14, weight: primary ? .semibold : .regular)).lineLimit(1).fixedSize()
            .padding(.horizontal, primary ? 15 : 10).frame(height: primary ? 38 : 32)
            .foregroundStyle(primary ? (dark ? Color(white: 0.1) : .white) : PaletteRole.text.swiftUI)
            .background(primary ? (dark ? Color(red: 0.96, green: 0.95, blue: 0.94) : Color(white: 0.1))
                        : PaletteRole.text.swiftUI.opacity(hovering ? 0.1 : 0),
                        in: RoundedRectangle(cornerRadius: 4))
            .contentShape(Rectangle())
            .onHover { hovering = $0 }
    }
}

extension View {
    func cinemaPlate(primary: Bool = false) -> some View { modifier(CinemaPlate(primary: primary)) }
}

/// The walls of the room, behind everything the Library shows and behind the row on top of the window.
struct CinemaWalls: View {
    let cinema: CinemaModel
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let wall = cinema.light.wall(cinema.depth, dark: scheme == .dark)
        wall.animation(.linear(duration: 0.7), value: wall)
    }
}
