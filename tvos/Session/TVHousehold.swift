import Foundation
import Observation

/// Whose library is open on an Apple TV that several people share. A phone can open another one for a film.
/// After that film the household has its own again.
@MainActor @Observable
final class TVHousehold {
    /// A film that ended can be followed by another one at once.
    static let grace = Duration.seconds(4)
    /// Somebody came and has chosen nothing. They look through their library on the phone meanwhile.
    static let patience = Duration.seconds(600)
    /// A film did not play, and nobody has pressed Try Again.
    static let trouble = Duration.seconds(30)

    private let session: TVSession
    /// The one that a phone has opened. Nobody is a guest whom the viewer chose on the TV.
    private(set) var guest: String?
    @ObservationIgnored private var hasWatched = false
    @ObservationIgnored private var since = ContinuousClock.now
    @ObservationIgnored private var last = Standing.idle
    @ObservationIgnored private var loop: Task<Void, Never>?

    private enum Standing { case idle, watching, failed }

    init(session: TVSession) { self.session = session }

    private var users: TVUsers? { session.users }
    private var standing: Standing {
        guard session.presentation != nil else { return .idle }
        return session.playback.phase == .failed ? .failed : .watching
    }

    func join(_ user: PhoneJoin) {
        try? users?.join(TVGrant(server: user.server, credential: user.credential), name: user.name, phone: user.phone)
    }

    /// For one film.
    func use(_ id: String) async {
        guard let users, users.list.contains(where: { $0.id == id }) else { return }
        session.cancelUpdateRestore()
        begin(id)
        await session.use(id)
    }

    /// The film of a guest comes back after an update.
    func comesBack(_ id: String) async {
        guard let users, users.list.contains(where: { $0.id == id }) else { return }
        begin(id)
        await session.use(id)
    }

    /// The viewer has chosen somebody with the remote of the TV. That holds until the next start.
    func viewerChose() { guest = nil }

    private func begin(_ id: String) {
        guest = id == users?.primaryID ? nil : id
        (hasWatched, since, last) = (false, session.clock(), .idle)
        guard loop == nil else { return }
        loop = Task { [weak self] in
            while !Task.isCancelled, let self, self.guest != nil {
                try? await Task.sleep(for: .seconds(1))
                await self.look()
            }
            self?.loop = nil
        }
    }

    /// Whether it is time for the household again. Asked once a second while there is a guest.
    func look() async {
        guard let guest, users?.currentID == guest, !session.asleep else { return }
        let now = standing
        if now != last { (last, since) = (now, session.clock()) }
        if now == .watching { hasWatched = true }
        let waited = since.duration(to: session.clock())
        switch now {
        case .watching: return
        case .idle where waited < (hasWatched ? Self.grace : Self.patience): return
        case .failed where waited < Self.trouble: return
        default: await goHome()
        }
    }

    private func goHome() async {
        guest = nil
        guard let users, let home = users.primaryID else { return }
        let leaving = users.currentID
        await session.use(home)
        // Their last phone has gone meanwhile.
        if let leaving, users.isLeftBehind(leaving) { try? users.remove(leaving) }
    }

    /// This phone is not paired any more, and whoever came with it goes too.
    func forget(phone: String) async {
        guard let users, let gone = try? users.forget(phone: phone) else { return }
        if let current = users.currentID, gone.contains(current) { await goHome() }
    }
}
