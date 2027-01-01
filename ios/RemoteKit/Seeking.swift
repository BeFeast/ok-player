import Foundation
import Observation

/// A place that is being chosen and is not sent yet. It ends in one seek or in none, so the picture on the TV
/// moves once. It knows nothing of the gesture: another way of choosing calls the same four functions.
@MainActor @Observable
public final class SeekDraft {
    /// Nil while nothing is being chosen.
    public private(set) var target: Double?
    /// Where playback was before the last seek.
    public private(set) var origin: Double?

    public init() {}

    public func choose(_ seconds: Double) { target = seconds }

    public func cancel() { target = nil }

    /// What to send, in whole seconds. Nil for a place less than a second from `position`.
    public func finish(at position: Double) -> Double? {
        guard let chosen = target?.rounded() else { return nil }
        target = nil
        guard abs(chosen - position) >= 1 else { return nil }
        origin = position
        return chosen
    }

    /// The way back can be used once.
    public func takeOrigin() -> Double? {
        defer { origin = nil }
        return origin
    }

    /// Another film, or the offer to go back is over.
    public func forgetOrigin() { origin = nil }
}

/// The arithmetic of a wide area that is dragged sideways: the higher the finger, the slower the film moves.
/// Points and seconds only, no views.
public struct SeekPad: Equatable, Sendable {
    /// One second is 12.5 points, wide enough to stop on.
    static let finest = 0.08
    /// How far up the next slower speed is, and how much further back it takes to leave it again.
    static let row = 46.0
    static let slack = 8.0
    /// A finger that rests and is lifted rolls a little. What it moved in this time does not count.
    static let settling = 0.08
    static let roll = 4.0

    private struct Sample: Equatable, Sendable {
        var time, x, y, target: Double
    }

    /// Seconds for one point, the fastest first.
    public let speeds: [Double]
    public private(set) var speed = 0
    public private(set) var target: Double
    private let last: Double
    private var x: Double
    private var y: Double
    /// The lowest place of the finger, where the fastest speed is.
    private var floor: Double
    private var samples: [Sample] = []

    public init(position: Double, duration: Double, width: Double, x: Double, y: Double) {
        speeds = Self.speeds(duration: duration, width: width)
        last = max(0, duration - 1)
        target = min(max(0, position), last)
        self.x = x
        self.y = y
        floor = y
    }

    /// Two swipes cross the whole film. The slowest is the same for every film, and the others lie evenly between.
    public static func speeds(duration: Double, width: Double) -> [Double] {
        let fastest = duration / (2 * max(width, 1))
        guard fastest > finest * 2 else { return [min(fastest, finest)] }
        return (0...3).map { fastest * pow(finest / fastest, Double($0) / 3) }
    }

    public var secondsPerPoint: Double { speeds[speed] }

    public mutating func move(x newX: Double, y newY: Double, time: Double) {
        samples.removeAll { $0.time < time - 1 }
        samples.append(Sample(time: time, x: x, y: y, target: target))
        floor = max(floor, newY)
        let up = floor - newY
        while speed < speeds.count - 1, up >= Double(speed + 1) * Self.row { speed += 1 }
        while speed > 0, up < Double(speed) * Self.row - Self.slack { speed -= 1 }
        // Only the way sideways counts, so a change of speed alone never moves the film.
        target = min(max(0, target + (newX - x) * secondsPerPoint), last)
        (x, y) = (newX, newY)
    }

    /// The finger is gone.
    public mutating func lift(time: Double) {
        guard let rest = samples.first(where: { $0.time >= time - Self.settling }),
              hypot(x - rest.x, y - rest.y) < Self.roll else { return }
        target = rest.target
    }
}

/// The marks of a ruler, for a scale in seconds for one point.
public enum SeekRuler {
    private static let steps: [Double] = [1, 5, 10, 30, 60, 300, 600, 1800, 3600, 7200]
    private static func step(_ points: Double, _ scale: Double) -> Double {
        steps.first { $0 / scale >= points } ?? steps[steps.count - 1]
    }

    public static func mark(_ secondsPerPoint: Double) -> Double { step(8, secondsPerPoint) }
    public static func label(_ secondsPerPoint: Double) -> Double { step(64, secondsPerPoint) }
}

extension TimeText {
    /// How far a seek goes: +21:25.
    public static func jump(_ seconds: Double) -> String { (seconds < 0 ? "−" : "+") + clock(abs(seconds.rounded())) }

    /// How much one swipe covers: 28 s, 3 min, 1 h 10 min.
    public static func span(_ seconds: Double) -> String {
        if seconds < 90 { return "\(Int(seconds.rounded())) s" }
        let minutes = Int((seconds / 60).rounded())
        return minutes < 60 ? "\(minutes) min" : minutes % 60 == 0 ? "\(minutes / 60) h" : "\(minutes / 60) h \(minutes % 60) min"
    }
}
