import Foundation
@testable import RemoteKit

/// Answers requests from a closure, so a test decides what each address says.
final class ScriptedTransport: Transport, @unchecked Sendable {
    typealias Answer = @Sendable (HTTPRequest, PlayerEndpoint) async throws -> HTTPReply
    private let lock = NSLock()
    private var log: [(request: HTTPRequest, endpoint: PlayerEndpoint)] = []
    private var answer: Answer

    init(_ answer: @escaping Answer) { self.answer = answer }

    var requests: [(request: HTTPRequest, endpoint: PlayerEndpoint)] { lock.withLock { log } }
    func change(_ answer: @escaping Answer) { lock.withLock { self.answer = answer } }

    func send(_ request: HTTPRequest, to endpoint: PlayerEndpoint, timeout: TimeInterval, bodyLimit: Int) async throws -> HTTPReply {
        let answer = lock.withLock { log.append((request, endpoint)); return self.answer }
        return try await answer(request, endpoint)
    }
}

func json(_ text: String, status: Int = 200, peer: PlayerAddress? = nil) -> HTTPReply {
    HTTPReply(response: HTTPResponse(status: status, body: Data(text.utf8)), peer: peer)
}

func infoJSON(id: String = "p1", name: String = "Desk", paired: Bool, protocolVersion: Int = 1) -> String {
    #"{"protocol":\#(protocolVersion),"id":"\#(id)","name":"\#(name)","platform":"linux","version":"1","paired":\#(paired),"#
        + #""capabilities":["browse"],"addresses":[{"host":"192.0.2.10","port":44650,"kind":"lan"}]}"#
}

func stateJSON(_ status: String = "playing", position: Double = 10, volume: Int = 80) -> String {
    #"{"revision":1,"status":"\#(status)","item":{"title":"Film"},"position":\#(position),"duration":100,"volume":\#(volume),"#
        + #""muted":false,"fullscreen":false,"can":{"seek":true},"message":null}"#
}

/// A counter tests can bump from any thread.
final class Counter: @unchecked Sendable {
    private let lock = NSLock()
    private var number = 0
    func next() -> Int { lock.withLock { number += 1; return number } }
    var value: Int { lock.withLock { number } }
}

func freshDefaults() -> UserDefaults {
    let name = "remote-tests-\(UUID().uuidString)"
    let defaults = UserDefaults(suiteName: name)!
    defaults.removePersistentDomain(forName: name)
    return defaults
}

@MainActor
func eventually(_ seconds: Double = 5, _ condition: () -> Bool) async -> Bool {
    let end = Date().addingTimeInterval(seconds)
    while Date() < end {
        if condition() { return true }
        try? await Task.sleep(for: .milliseconds(10))
    }
    return condition()
}
