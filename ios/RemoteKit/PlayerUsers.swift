import Foundation

/// An account of a player that several people share. The player tells a phone only of that of the household and of
/// those this phone has brought.
public struct PlayerUser: Decodable, Identifiable, Equatable, Sendable {
    /// The server and the account. The same account has the same id on this phone.
    public var id: String
    public var name: String
    public var household: Bool
    public var current: Bool

    enum CodingKeys: String, CodingKey { case id, name, household, current }

    public init(id: String, name: String, household: Bool = false, current: Bool = false) {
        (self.id, self.name, self.household, self.current) = (id, name, household, current)
    }

    public init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        id = try box.decode(String.self, forKey: .id)
        name = try box.decode(String.self, forKey: .name)
        household = try box.decodeIfPresent(Bool.self, forKey: .household) ?? false
        current = try box.decodeIfPresent(Bool.self, forKey: .current) ?? false
    }
}

public struct PlayerUsers: Decodable, Equatable, Sendable {
    /// Where this phone can sign in too. Nil while the player has no sign-in.
    public var server: String?
    public var users: [PlayerUser]
    /// Somebody watches whose library this phone may not see.
    public var busy: Bool?

    public init(server: String? = nil, users: [PlayerUser], busy: Bool? = nil) {
        (self.server, self.users, self.busy) = (server, users, busy)
    }

    /// The account of the household that this phone has no sign-in for yet.
    public func offered(known: [String]) -> PlayerUser? {
        guard server != nil else { return nil }
        return users.first { $0.household && !known.contains($0.id) }
    }
}

/// What a phone asks about accounts. Only a player with the capability `users` answers.
public protocol UserCalls: Sendable {
    func users() async throws -> PlayerUsers
    /// The household lets this phone in, which shows `code`.
    func approve(code: String) async throws
    /// The player shows a code for this phone to approve.
    func join() async throws -> String
    /// Throws `not_approved` while it is not.
    func finishJoin() async throws
    func use(_ user: String) async throws
}

/// Opens an account of this phone on a player, and brings it there first if the player does not have it.
public enum UserVisit {
    public enum Failure: Error, Equatable {
        /// The server did not take the code from this phone.
        case refused
        /// The player has not changed over.
        case silent
    }

    /// `approve` signs the player in on the server, as the account that is open on this phone.
    @MainActor public static func open(_ user: String, on player: UserCalls, valid: () -> Bool, approve: (_ code: String) async -> Bool,
                                       wait: () async throws -> Void = { try await Task.sleep(for: .milliseconds(500)) }) async throws {
        func check() throws {
            try Task.checkCancellation()
            guard valid() else { throw CancellationError() }
        }
        var list = try await player.users()
        try check()
        if !list.users.contains(where: { $0.id == user }) {
            let code = try await player.join()
            try check()
            guard await approve(code) else { throw Failure.refused }
            try check()
            try await finish(on: player, check: check, wait: wait)
            list = try await player.users()
            try check()
        }
        if list.users.contains(where: { $0.id == user && $0.current }) { return }
        try await player.use(user)
        for _ in 0..<40 {
            try check()
            if try await player.users().users.contains(where: { $0.id == user && $0.current }) { return }
            try await wait()
        }
        throw Failure.silent
    }

    /// The server may take a moment to tell the player.
    @MainActor private static func finish(on player: UserCalls, check: () throws -> Void, wait: () async throws -> Void) async throws {
        for attempt in 1... {
            do { return try await player.finishJoin() } catch let fault as PlayerFault where fault.code == "not_approved" && attempt < 6 {
                try await wait()
                try check()
            }
        }
    }
}
