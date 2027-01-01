import RemoteKit
import SwiftUI
import UIKit.UIGestureRecognizerSubclass

/// Seeking without aiming: a finger anywhere from the picture down to the buttons moves the film, and the
/// higher it goes, the slower. The player gets one seek, when the finger is gone.
/// Another way to seek takes the place of this view in NowPlayingView and keeps SeekDraft.
struct SeekArea<Picture: View>: View {
    @Environment(AppModel.self) private var model
    var state: PlayerState
    @ViewBuilder var picture: Picture

    @State private var draft = SeekDraft()
    @State private var pad: SeekPad?
    @State private var touch = SeekTouch()
    @State private var now = Date()
    @State private var width = 1.0

    private var duration: Double { state.duration ?? 0 }
    private var canSeek: Bool { state.can.seek && duration > 0 && model.link.phase == .connected }
    private var position: Double { model.link.position(at: now) }
    private var shown: Double { draft.target ?? position }
    private var showsSpeeds: Bool { (pad?.speeds.count ?? 0) > 1 }

    var body: some View {
        VStack(spacing: 12) {
            picture
                // The list of speeds needs the whole width, and a poster is narrow.
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .opacity(showsSpeeds ? 0 : 1)
                .overlay { if let pad, showsSpeeds { SpeedList(pad: pad, width: width) } }
            VStack(spacing: 6) {
                readout
                if duration > 0 { FilmLine(position: position, target: draft.target, duration: duration).frame(height: 16) }
            }
            Group {
                if let pad {
                    Ruler(target: pad.target, position: position, duration: duration, scale: pad.secondsPerPoint)
                        .animation(.snappy(duration: 0.2), value: pad.speed)
                } else if canSeek, draft.origin == nil {
                    Text("Swipe here to seek. Slide up to slow down.").font(.footnote).foregroundStyle(Color(.textMuted))
                        .lineLimit(2).minimumScaleFactor(0.7).multilineTextAlignment(.center).accessibilityHidden(true)
                } else {
                    Color.clear
                }
            }
            .frame(height: 44)
            // One fixed line, so that nothing moves when a drag begins. Larger, its words would not fit.
            .dynamicTypeSize(...DynamicTypeSize.xxLarge)
        }
        .background { GeometryReader { space in Color.clear.onAppear { width = space.size.width }.onChange(of: space.size.width) { width = $1 } } }
        .overlay { SidewaysDrag(onChange: drag) }
        .overlay(alignment: .bottom) { if pad == nil, canSeek, let origin = draft.origin { backButton(origin) } }
        .onChange(of: canSeek) { if !canSeek { cancel() } }
        .onChange(of: state.item) {
            cancel()
            draft.forgetOrigin()
        }
        .task {
            while !Task.isCancelled {
                now = Date()
                try? await Task.sleep(for: .milliseconds(500))
            }
        }
        .task(id: draft.origin) {
            guard draft.origin != nil, (try? await Task.sleep(for: .seconds(30))) != nil else { return }
            draft.forgetOrigin()
        }
    }

    private var readout: some View {
        HStack(alignment: .firstTextBaseline) {
            Text(TimeText.clock(shown)).font(.largeTitle.bold()).foregroundStyle(Color(.text))
            if let target = draft.target {
                Text(TimeText.jump(target - position)).font(.title3.weight(.semibold)).foregroundStyle(Color(.link))
            }
            Spacer(minLength: 8)
            if duration > 0 { Text("-" + TimeText.clock(max(0, duration - shown))).font(.subheadline).foregroundStyle(Color(.textMuted)) }
        }
        .monospacedDigit()
        .lineLimit(1)
        .minimumScaleFactor(0.6)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Position")
        .accessibilityValue(TimeText.clock(shown))
        .accessibilityIdentifier("position")
        .accessibilityAdjustableAction { direction in
            guard canSeek else { return }
            let step = max(1, duration / 20)
            seek(min(max(0, position + (direction == .increment ? step : -step)), max(0, duration - 1)))
        }
    }

    private func backButton(_ origin: Double) -> some View {
        Button {
            if let origin = draft.takeOrigin() { seek(origin) }
        } label: {
            Label("Back to \(TimeText.clock(origin))", systemImage: "arrow.uturn.backward")
                .font(.subheadline.weight(.semibold)).monospacedDigit().foregroundStyle(Color(.link))
                .padding(.horizontal, 18).frame(height: 44)
                .background(Color(.selected), in: Capsule()).contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("seek-back")
    }

    private func drag(_ event: SidewaysDrag.Event) {
        let time = ProcessInfo.processInfo.systemUptime
        switch event {
        case .began(let point):
            guard canSeek else { return }
            now = Date()
            let begun = SeekPad(position: position, duration: duration, width: width, x: point.x, y: point.y)
            pad = begun
            draft.choose(begun.target)
            touch.begin()
        case .moved(let point):
            guard var next = pad else { return }
            let before = next
            next.move(x: point.x, y: point.y, time: time)
            pad = next
            draft.choose(next.target)
            touch.feel(from: before, to: next, time: time)
        case .ended:
            guard var last = pad else { return }
            last.lift(time: time)
            draft.choose(last.target)
            pad = nil
            now = Date()
            if let target = draft.finish(at: position) { seek(target) }
        case .cancelled:
            cancel()
        }
    }

    private func cancel() {
        pad = nil
        draft.cancel()
    }

    private func seek(_ target: Double) {
        model.link.send(.seek(target))
        now = Date()
    }
}

/// What the finger feels: each mark of the ruler, and harder each change of speed.
@MainActor
private final class SeekTouch {
    private let mark = UISelectionFeedbackGenerator()
    private let speed = UIImpactFeedbackGenerator(style: .medium)
    private var last = 0.0

    func begin() {
        mark.prepare()
        speed.prepare()
    }

    func feel(from old: SeekPad, to new: SeekPad, time: Double) {
        if old.speed != new.speed { return speed.impactOccurred() }
        let step = SeekRuler.mark(new.secondsPerPoint)
        // A fast swipe passes more marks than can be told apart.
        guard (old.target / step).rounded(.down) != (new.target / step).rounded(.down), time - last > 0.04 else { return }
        last = time
        mark.selectionChanged()
    }
}

/// The speeds, the slowest on top as under the finger.
private struct SpeedList: View {
    var pad: SeekPad
    var width: Double
    private static let names = ["Fast", "Medium", "Slow", "Seconds"]

    var body: some View {
        VStack(spacing: 0) {
            ForEach(Array(pad.speeds.enumerated().reversed()), id: \.offset) { index, speed in
                HStack {
                    Text(Self.names[index]).fontWeight(.semibold)
                    Spacer()
                    Text("swipe = " + TimeText.span(speed * width)).monospacedDigit()
                }
                .font(.subheadline)
                .foregroundStyle(Color(index == pad.speed ? .onAccent : .text))
                .padding(.horizontal, 16)
                .frame(height: 46)
                .background(index == pad.speed ? Color(.accent) : Color(.surfaceRaised))
            }
        }
        .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
        .accessibilityHidden(true)
    }
}

/// The whole film: what has played, and the way to the chosen place.
private struct FilmLine: View {
    var position: Double
    var target: Double?
    var duration: Double

    var body: some View {
        GeometryReader { space in
            let at = { (seconds: Double) -> CGFloat in space.size.width * CGFloat(min(max(seconds / duration, 0), 1)) }
            ZStack(alignment: .leading) {
                Capsule().fill(Color(.borderSubtle)).frame(height: 6)
                Capsule().fill(Color(.accent)).frame(width: max(6, at(position)), height: 6)
                if let target {
                    Rectangle().fill(Color(.link).opacity(0.45)).frame(width: abs(at(target) - at(position)), height: 6)
                        .offset(x: min(at(target), at(position)))
                    Capsule().fill(Color(.text)).frame(width: 5, height: 16).offset(x: min(max(at(target) - 2.5, 0), space.size.width - 5))
                }
            }
            .frame(maxHeight: .infinity)
        }
        .accessibilityHidden(true)
    }
}

/// The film passes under a line that stands still, exactly as far as the finger moves.
private struct Ruler: View, Animatable {
    var target: Double
    var position: Double
    var duration: Double
    var scale: Double

    var animatableData: Double {
        get { log(scale) }
        set { scale = exp(newValue) }
    }

    var body: some View {
        Canvas { canvas, size in
            let middle = Double(size.width) / 2
            func x(_ seconds: Double) -> Double { middle + (seconds - target) / scale }
            func fill(_ rect: CGRect, _ role: PaletteRole) { canvas.fill(Path(rect), with: .color(Color(role))) }
            let mark = SeekRuler.mark(scale), label = SeekRuler.label(scale)
            var index = max(0, ((target - middle * scale) / mark).rounded(.up))
            while index * mark <= min(duration, target + middle * scale) {
                let seconds = index * mark
                let isNamed = seconds.truncatingRemainder(dividingBy: label) == 0
                fill(CGRect(x: x(seconds) - 0.5, y: 4, width: 1, height: isNamed ? 16 : 9), isNamed ? .text : .border)
                // A name at the edge would be cut off.
                if isNamed, (28...max(28, Double(size.width) - 28)).contains(x(seconds)) {
                    canvas.draw(Text(TimeText.clock(seconds)).font(.caption2.monospacedDigit()).foregroundStyle(Color(.textMuted)),
                                at: CGPoint(x: x(seconds), y: 32))
                }
                index += 1
            }
            fill(CGRect(x: x(position) - 1, y: 0, width: 2, height: 22), .link)
            fill(CGRect(x: middle - 1.5, y: 0, width: 3, height: 24), .accent)
        }
        .accessibilityHidden(true)
    }
}

/// A drag that begins sideways or up. One that begins down is left to the sheet, which it closes.
private struct SidewaysDrag: UIViewRepresentable {
    enum Event {
        case began(CGPoint), moved(CGPoint), ended, cancelled
    }

    var onChange: (Event) -> Void

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        view.addGestureRecognizer(Recognizer(target: context.coordinator, action: #selector(Coordinator.changed)))
        return view
    }

    func updateUIView(_ view: UIView, context: Context) { context.coordinator.onChange = onChange }

    @MainActor
    final class Coordinator: NSObject {
        var onChange: (Event) -> Void = { _ in }

        @objc func changed(_ drag: UIGestureRecognizer) {
            let point = drag.location(in: drag.view)
            switch drag.state {
            case .began: onChange(.began(point))
            case .changed: onChange(.moved(point))
            case .ended: onChange(.ended)
            case .cancelled: onChange(.cancelled)
            default: break
            }
        }
    }

    private final class Recognizer: UIGestureRecognizer {
        private var finger: UITouch?
        private var start = CGPoint.zero

        override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
            for touch in touches {
                if finger == nil {
                    finger = touch
                    start = touch.location(in: view)
                } else {
                    ignore(touch, for: event)
                }
            }
        }

        override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent) {
            guard let finger, touches.contains(finger) else { return }
            guard state == .possible else { state = .changed; return }
            let point = finger.location(in: view)
            let (right, down) = (point.x - start.x, point.y - start.y)
            guard hypot(right, down) >= 8 else { return }
            state = down > abs(right) ? .failed : .began
        }

        override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent) {
            guard let finger, touches.contains(finger) else { return }
            state = state == .possible ? .failed : .ended
        }

        override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent) {
            guard let finger, touches.contains(finger) else { return }
            state = state == .possible ? .failed : .cancelled
        }

        /// The sheet has a pan of its own, and one quick movement can be enough for both at once. It waits
        /// for this one, which fails as soon as the finger goes down.
        override func shouldBeRequiredToFail(by other: UIGestureRecognizer) -> Bool { other is UIPanGestureRecognizer }

        override func reset() {
            super.reset()
            finger = nil
        }
    }
}
