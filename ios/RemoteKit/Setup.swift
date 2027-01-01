#if DEBUG || OKP_REMOTE_SETUP
import Foundation

/// Pairing and one check without a finger on the screen, for a phone whose developer starts the app over the
/// cable or Wi-Fi. Only the environment of a launch asks for it, and neither a link nor another app can set that.
/// The app calls this only in a build made for it (OKP_REMOTE_SETUP, see build.sh).
@MainActor public struct RemoteSetup {
    public let address: PlayerAddress?
    public let check: PlayerAction?

    /// Nil when this launch asks for nothing.
    public init?(environment: [String: String]) {
        address = environment["OKP_PAIR_ADDRESS"].flatMap(TypedAddress.parse)
        switch environment["OKP_REMOTE_CHECK"] {
        case "play": check = .play
        case "pause": check = .pause
        default: check = nil
        }
        if address == nil, check == nil { return nil }
    }

    /// The same way as on the screen: the player shows its code after the phone has asked, so the code comes later.
    /// One code, one try. What is reported names neither the address nor the code.
    public static func pair(_ pairing: Pairing, clientName: String, files: SetupFiles,
                            pause: () async throws -> Void = { try await Task.sleep(for: .milliseconds(250)) }) async -> RememberedPlayer? {
        files.dropCode()
        let report = files.report
        report("connecting")
        await pairing.start(clientName: clientName)
        if case .enterCode(let expires) = pairing.phase {
            // Only a file that comes after this line is an answer to it.
            files.dropCode()
            report("waiting for the code")
            var typed: String?
            while typed == nil, expires > Date(), !Task.isCancelled {
                typed = files.takeCode()
                if typed == nil { try? await pause() }
            }
            guard let typed else {
                await pairing.cancel()
                report("no code in time")
                return nil
            }
            await pairing.type(typed)
        }
        switch pairing.phase {
        case .done(let player):
            report("paired")
            return player
        case .failed(let title, _): report("failed: \(title)")
        default:
            report(pairing.hint?.hasPrefix("No answer") == true ? "no answer" : "wrong code")
            await pairing.cancel()
        }
        return nil
    }

    /// One command to the paired player, and what it says it does now.
    public static func run(_ action: PlayerAction, report: (String) -> Void, send: (PlayerCommand) async throws -> PlayerState) async {
        do {
            let state = try await send(PlayerCommand(action))
            report("\(action): the player is \(state.status.rawValue)")
        } catch let fault as PlayerFault {
            report("\(action): refused, \(fault.code)")
        } catch { report("\(action): no answer") }
    }
}

/// How the developer's computer and the app talk while it pairs. The files lie in the app's own container, where only
/// the app and that computer can write.
public struct SetupFiles {
    /// One line for every step, so that none is missed. None holds an address or a code.
    public let result: URL
    public let code: URL
    /// Another one for every launch: a line from an earlier launch is not taken for a new one.
    private let run: String

    public init(directory: URL, run: String = UUID().uuidString.lowercased()) {
        result = directory.appendingPathComponent("RemoteSetup.txt")
        code = directory.appendingPathComponent("PairCode.txt")
        self.run = run
        try? FileManager.default.removeItem(at: result)
    }

    public func report(_ line: String) {
        let before = (try? Data(contentsOf: result)) ?? Data()
        let time = ISO8601DateFormatter().string(from: Date())
        try? (before + Data("\(time) \(run) \(line)\n".utf8)).write(to: result, options: .atomic)
    }

    func dropCode() { try? FileManager.default.removeItem(at: code) }

    /// Nil while there is none. It is gone after it was read, whatever was in it. What is not six letters is a wrong code.
    func takeCode() -> String? {
        guard let data = try? Data(contentsOf: code), !data.isEmpty else { return nil }
        dropCode()
        let isCode = data.count == 6 && data.allSatisfy { (65...90).contains($0) || (97...122).contains($0) }
        return isCode ? String(decoding: data, as: UTF8.self) : ""
    }
}
#endif
