import Foundation
import Observation

/// Somebody who has signed in on this device. The name is the one the server gave.
struct TVUser: Identifiable, Equatable {
    let id: String
    let name: String
}

/// The secure store of the device, by name.
protocol TVSecretItems {
    func read(_ name: String) throws -> Data?
    func write(_ data: Data, _ name: String) throws
    func delete(_ name: String) throws
}

/// Everybody who has signed in on this device, and the one who is in use. Each has a sign-in and libraries of
/// their own. The names and the grants are in the secure store only.
@Observable
final class TVUsers: TVStore {
    /// Where a version that knows one sign-in keeps it. That of `all` counts. This one stays beside it, so that
    /// going back to such a version costs no sign-in.
    static let single = "current"
    static let all = "users"

    private struct Entry: Codable {
        let id: String
        var name: String?
        var grant: TVGrant
        /// The file with their places, once the core has said it.
        var document: String?
        /// The phones of this one, by their ids. Nil: somebody signed in on the device itself.
        var phones: [String]?
        /// A phone has brought the sign-in, and it goes with the last of them.
        var isBrought: Bool?
    }
    private struct Book: Codable {
        var version = 1
        var users: [Entry] = []
        var current: String?
        /// Whom a shared device starts with. Nil: the first one.
        var primary: String?
    }

    private(set) var list: [TVUser] = []
    private(set) var currentID: String?
    /// A shared device comes back to this one with every start.
    private(set) var primaryID: String?
    /// Somebody else is about to sign in. The one in use before stays chosen until that has worked.
    private(set) var isAdding = false
    @ObservationIgnored private(set) var source = TVGrantSource.none
    @ObservationIgnored private let items: TVSecretItems
    @ObservationIgnored private var book: Book?
    /// The name of a sign-in that is not saved yet.
    @ObservationIgnored private var name: String?
    @ObservationIgnored private var document: String?
    /// An operator can hand a grant over at launch. It is saved before its source goes.
    @ObservationIgnored private let handedOver: ((_ save: (TVGrant) throws -> Void) throws -> TVGrantSource?)?

    /// An Apple TV belongs to a household. A phone goes on with whoever used it last.
    @ObservationIgnored private let isShared: Bool

    init(items: TVSecretItems, isShared: Bool = false, handedOver: ((_ save: (TVGrant) throws -> Void) throws -> TVGrantSource?)? = nil) {
        (self.items, self.isShared, self.handedOver) = (items, isShared, handedOver)
    }

    var primary: TVUser? { list.first { $0.id == primaryID } }

    var current: TVUser? { isAdding ? nil : list.first { $0.id == currentID } }

    // MARK: The sign-in in use, as the session asks for it

    func load() throws -> TVGrant? {
        source = .none
        let book = try open()
        if !isAdding, let handedOver, let from = try handedOver({ try self.save($0) }) {
            source = from
            if let id = currentID { try startWith(id) }
            return try current(of: open())
        }
        guard !isAdding, let grant = current(of: book) else { return nil }
        source = .keychain
        return grant
    }

    private func current(of book: Book) -> TVGrant? { book.users.first { $0.id == book.current }?.grant }

    /// Nil takes away the one in use, and nobody else.
    func save(_ grant: TVGrant?) throws {
        var book = try open()
        if let grant {
            let id = Self.id(of: grant) ?? (isAdding ? nil : book.current) ?? UUID().uuidString
            if let index = book.users.firstIndex(where: { $0.id == id }) {
                book.users[index].grant = grant
                book.users[index].name = name ?? book.users[index].name
                book.users[index].document = document ?? book.users[index].document
            } else {
                book.users.append(Entry(id: id, name: name, grant: grant, document: document))
            }
            book.current = id
            (isAdding, name, document) = (false, nil, nil)
        } else {
            (name, document) = (nil, nil)
            guard !isAdding else { return }
            book.users.removeAll { $0.id == book.current }
            book.current = nil
        }
        try write(book)
    }

    /// The server may have another name for somebody by now.
    func signedIn(as name: String) {
        (self.name, document) = (name, nil)
        note { $0.name = name }
    }

    func keepsPlaces(in document: String) {
        self.document = document
        note { $0.document = document }
    }

    func document(of id: String) -> String? { book?.users.first { $0.id == id }?.document }

    /// The next launch learns what could not be written now.
    private func note(_ change: (inout Entry) -> Void) {
        guard !isAdding, var book, let index = book.users.firstIndex(where: { $0.id == book.current }) else { return }
        let before = book.users[index]
        change(&book.users[index])
        guard (before.name, before.document) != (book.users[index].name, book.users[index].document) else { return }
        try? write(book)
    }

    // MARK: Changing over

    func choose(_ id: String) throws {
        var book = try open()
        guard book.users.contains(where: { $0.id == id }) else { return }
        (isAdding, name, document) = (false, nil, nil)
        book.current = id
        try write(book)
    }

    /// A phone has brought the sign-in of its owner. Nothing changes for whoever watches now.
    func join(_ grant: TVGrant, name: String, phone: String) throws {
        var book = try open()
        let id = Self.id(of: grant) ?? UUID().uuidString
        let index = book.users.firstIndex { $0.id == id } ?? book.users.endIndex
        if index == book.users.endIndex { book.users.append(Entry(id: id, name: name, grant: grant, isBrought: true)) }
        book.users[index].name = name
        book.users[index].grant = grant
        book.users[index].phones = (book.users[index].phones ?? []).filter { $0 != phone } + [phone]
        try write(book)
    }

    func phones(of id: String) -> [String] { book?.users.first { $0.id == id }?.phones ?? [] }

    /// This phone is not paired any more. Returns those who came with it and have no other one.
    func forget(phone: String) throws -> [String] {
        var book = try open()
        for index in book.users.indices { book.users[index].phones?.removeAll { $0 == phone } }
        let gone = book.users.filter { $0.isBrought == true && $0.phones?.isEmpty != false }.map(\.id)
        // The one in use leaves when they have watched.
        book.users.removeAll { gone.contains($0.id) && $0.id != book.current }
        try write(book)
        return gone
    }

    func isLeftBehind(_ id: String) -> Bool {
        book?.users.contains { $0.id == id && $0.isBrought == true && $0.phones?.isEmpty != false } == true
    }

    func remove(_ id: String) throws {
        var book = try open()
        guard id != book.current else { return }
        book.users.removeAll { $0.id == id }
        try write(book)
    }

    func startWith(_ id: String) throws {
        var book = try open()
        guard book.users.contains(where: { $0.id == id }) else { return }
        book.primary = id
        try write(book)
    }

    func beginAdding() { (isAdding, name, document) = (true, nil, nil) }
    func cancelAdding() { (isAdding, name, document) = (false, nil, nil) }

    // MARK: The book

    private func open() throws -> Book {
        if let book { return book }
        if let data = try items.read(Self.all) {
            // One that cannot be read is never replaced.
            var book = try JSONDecoder().decode(Book.self, from: data)
            guard book.version == 1 else { throw TVFailure.storage }
            if isShared { book.current = Self.primary(of: book) }
            // An update that was cut off, or an older version in between, leaves another one there.
            try? keepForOlderVersions(book)
            publish(book)
            return book
        }
        guard let data = try items.read(Self.single) else {
            let book = Book()
            publish(book)
            return book
        }
        let grant = try JSONDecoder().decode(TVGrant.self, from: data)
        let id = Self.id(of: grant) ?? UUID().uuidString
        let book = Book(users: [Entry(id: id, name: nil, grant: grant)], current: id)
        // Without the copy the first one stays, and the next launch or change tries again.
        do { try write(book) } catch { publish(book) }
        return book
    }

    /// What was chosen counts for this launch, also when it could not be kept.
    private func write(_ book: Book) throws {
        publish(book)
        let data = try JSONEncoder().encode(book)
        try items.write(data, Self.all)
        // The sign-in from before is touched only when its copy is really there.
        guard try items.read(Self.all) == data else { throw TVFailure.storage }
        try keepForOlderVersions(book)
    }

    /// The one in use, and on a shared device that of the household: a guest must not stay there. Nobody
    /// after a sign-out.
    private func keepForOlderVersions(_ book: Book) throws {
        let id = isShared ? Self.primary(of: book) : book.current
        let wanted = book.users.first { $0.id == id }?.grant
        let there = try items.read(Self.single)
        guard let wanted else {
            if there != nil { try items.delete(Self.single) }
            return
        }
        if let there, (try? JSONDecoder().decode(TVGrant.self, from: there)) == wanted { return }
        try items.write(JSONEncoder().encode(wanted), Self.single)
    }

    private func publish(_ book: Book) {
        self.book = book
        list = book.users.map { TVUser(id: $0.id, name: $0.name ?? "Jellyfin user") }
        currentID = book.current
        primaryID = Self.primary(of: book)
    }

    private static func primary(of book: Book) -> String? {
        let own = book.users.first { $0.id == book.primary } ?? book.users.first { $0.isBrought != true }
        return own?.id
    }

    /// The same account of the same server has the same id, whatever its token.
    private static func id(of grant: TVGrant) -> String? {
        guard let data = Data(base64Encoded: grant.credential),
              let fields = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let server = (fields["server_id"] as? String).flatMap(UUID.init(any:)),
              let user = (fields["user_id"] as? String).flatMap(UUID.init(any:)) else { return nil }
        return "\(server.uuidString) \(user.uuidString)"
    }
}

private extension UUID {
    /// Servers write ids with or without hyphens.
    init?(any text: String) {
        let hex = Array(text.replacingOccurrences(of: "-", with: ""))
        guard hex.count == 32 else { return nil }
        let parts = [hex[0..<8], hex[8..<12], hex[12..<16], hex[16..<20], hex[20..<32]].map { String($0) }
        self.init(uuidString: parts.joined(separator: "-"))
    }
}

extension TVStore {
    func signedIn(as name: String) {}
    func keepsPlaces(in document: String) {}
}
