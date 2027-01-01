import AppKit
import COKPCore
import ImageIO
import Observation

/// Movie-level credits and library matches projected by the core.
struct FocusMovie: Decodable {
    struct Person: Decodable {
        let name: String
        let role: String?

        var initials: String {
            String(name.split(whereSeparator: \.isWhitespace).prefix(2).compactMap(\.first)).uppercased()
        }
    }

    struct Chapter: Decodable, Equatable {
        let name: String
        let startSeconds: Double
    }

    struct OtherMovie: Decodable {
        let title: String
        let year: Int?
    }

    let title: String
    let verifiedScenes, local: Bool?
    let cast: [Person]
    let chapters: [Chapter]
    let otherMovies: [OtherMovie]
}

@MainActor @Observable
final class FocusOverlay {
    typealias Load = @MainActor (Int?) async -> Data?
    typealias Portrait = @MainActor (Int) async -> Data?
    typealias People = @MainActor (Double) -> OnScreen?
    typealias Seek = @MainActor (Double) -> Void

    @ObservationIgnored private(set) weak var panel: NSView?
    @ObservationIgnored private(set) var work: Task<Void, Never>?
    @ObservationIgnored private(set) var portraitWork: Task<Void, Never>?
    @ObservationIgnored private var load: Load?
    @ObservationIgnored private var portrait: Portrait?
    @ObservationIgnored var onClose: (() -> Void)?
    @ObservationIgnored private var seek: Seek?
    @ObservationIgnored private var positionSeconds = 0.0

    struct Scene: Decodable, Equatable {
        let visible: [String]
        let music, fact, source: String?

        static func read(_ seconds: Double, originalAudio: Bool) -> Self? {
            guard let raw = okp_reference_scene_at(seconds, originalAudio) else { return nil }
            defer { okp_string_free(raw) }
            return try? JSONDecoder().decode(Self.self, from: Data(bytes: raw, count: strlen(raw)))
        }
    }

    /// Positions in the film's cast. The core prepares these ahead of time.
    struct OnScreen: Decodable, Equatable {
        enum State: String, Decodable { case ready, preparing, offline }
        let visible: [Int]
        let state: State
    }

    @ObservationIgnored private var people: People?
    /// Between two questions while the core is still at work. A paused film sends no ticks.
    @ObservationIgnored var rest: @MainActor () async -> Void = { try? await Task.sleep(for: .seconds(1)) }
    @ObservationIgnored private(set) var peopleWork: Task<Void, Never>?
    private(set) var onScreen: OnScreen?
    @ObservationIgnored var originalAudio = false
    private(set) var scene: Scene?
    private(set) var movie: FocusMovie?
    private(set) var portraits: [Int: CGImage] = [:]
    private(set) var chapter: FocusMovie.Chapter?
    private(set) var actorIndex: Int?
    private(set) var otherMovies: [FocusMovie.OtherMovie] = []
    private(set) var loading = false
    private(set) var failed = false
    /// It failed because the core has not checked the folders yet.
    private(set) var foldersLoading = false
    @ObservationIgnored var pause: @MainActor (TimeInterval) async -> Void = { try? await Task.sleep(for: .seconds($0)) }

    var isVisible: Bool { panel?.superview != nil }
    var castCount: Int { movie?.cast.count ?? 0 }
    var otherMovieCount: Int { otherMovies.count }
    var actor: FocusMovie.Person? {
        guard let actorIndex, let movie, movie.cast.indices.contains(actorIndex) else { return nil }
        return movie.cast[actorIndex]
    }

    func show(in parent: NSView, positionSeconds: Double, load: @escaping Load,
              portrait: Portrait? = nil, people: People? = nil, seek: @escaping Seek) {
        dismiss()
        self.load = load
        self.portrait = portrait
        self.people = people
        self.seek = seek
        self.positionSeconds = positionSeconds
        request(nil)

        let panel = PalettePanel(fill: NSColor.fromSRGB(0x101116).withAlphaComponent(0.73),
                                 border: NSColor.white.withAlphaComponent(0.2), radius: 18)
        panel.appearance = NSAppearance(named: .darkAqua)
        panel.installBackdrop(.hudWindow)
        panel.translatesAutoresizingMaskIntoConstraints = false
        parent.addSubview(panel)
        self.panel = panel

        // Keep the window resizable down to its playback minimum and leave
        // room for the transport even when the controls are currently hidden.
        let width = panel.widthAnchor.constraint(equalToConstant: 302)
        let height = panel.heightAnchor.constraint(equalToConstant: 150)
        width.priority = .defaultLow
        height.priority = .defaultLow
        let host = FirstClickHostingView(rootView: FocusView(overlay: self) { [weak height] naturalHeight in
            height?.constant = min(510, ceil(naturalHeight))
        })
        host.sizingOptions = []
        host.translatesAutoresizingMaskIntoConstraints = false
        panel.addSubview(host)
        NSLayoutConstraint.activate([
            panel.topAnchor.constraint(equalTo: parent.safeAreaLayoutGuide.topAnchor, constant: 8),
            panel.trailingAnchor.constraint(equalTo: parent.trailingAnchor, constant: -14),
            panel.bottomAnchor.constraint(lessThanOrEqualTo: parent.bottomAnchor, constant: -100),
            panel.widthAnchor.constraint(lessThanOrEqualTo: parent.widthAnchor, multiplier: 0.54),
            width, height,
            host.topAnchor.constraint(equalTo: panel.topAnchor),
            host.leadingAnchor.constraint(equalTo: panel.leadingAnchor),
            host.trailingAnchor.constraint(equalTo: panel.trailingAnchor),
            host.bottomAnchor.constraint(equalTo: panel.bottomAnchor),
        ])
    }

    func dismiss() {
        clearRequest()
        portraitWork?.cancel()
        portraitWork = nil
        peopleWork?.cancel()
        peopleWork = nil
        portraits = [:]
        panel?.removeFromSuperview()
        panel = nil
        load = nil
        portrait = nil
        seek = nil
        people = nil
        onScreen = nil
        scene = nil
        movie = nil
        chapter = nil
    }

    func update(positionSeconds: Double) {
        self.positionSeconds = positionSeconds
        let next = movie?.verifiedScenes == true ? Scene.read(positionSeconds, originalAudio: originalAudio) : nil
        if scene != next { scene = next }
        updatePeople()
        let current = movie?.chapters.last { $0.startSeconds >= 0 && $0.startSeconds <= positionSeconds }
        // Playback ticks within a chapter should not invalidate the view.
        if current != chapter { chapter = current }
    }

    private func updatePeople() {
        let seen = movie == nil ? nil : people?(positionSeconds)
        if onScreen != seen { onScreen = seen }
        guard isVisible, let seen, seen.state != .ready else {
            peopleWork?.cancel()
            peopleWork = nil
            return
        }
        guard peopleWork == nil else { return }
        // Reads memory only. It ends with the answer, with the switch and with the panel.
        peopleWork = Task { [weak self, rest] in
            while true {
                await rest()
                guard !Task.isCancelled, let self else { return }
                updatePeople()
            }
        }
    }

    func restartChapter() {
        if let chapter { seek?(chapter.startSeconds) }
    }

    func selectActor(_ index: Int) {
        guard movie?.cast.indices.contains(index) == true else { return }
        request(index)
    }

    func showCast() {
        if actorIndex != nil { clearRequest() }
    }

    private func clearRequest() {
        work?.cancel()
        work = nil
        actorIndex = nil
        otherMovies = []
        loading = false
        failed = false
        foldersLoading = false
    }

    func retry() {
        if failed { request(actorIndex) }
    }

    private func request(_ index: Int?) {
        guard let load else { return }
        clearRequest()
        actorIndex = index
        loading = true
        work = Task { [weak self, pause] in
            guard !Task.isCancelled else { return }
            let data = await FolderWait.read(pause: pause) { await load(index) }
            // A request can still finish after Back, dismissal or a new show.
            guard !Task.isCancelled, let self else { return }
            self.loading = false
            guard let data, let result = try? JSONDecoder().decode(FocusMovie.self, from: data) else {
                self.failed = true
                self.foldersLoading = FolderWait.holds(data)
                return
            }
            if index == nil {
                self.movie = result
                self.update(positionSeconds: self.positionSeconds)
                self.loadPortraits()
            } else {
                self.otherMovies = result.otherMovies
            }
        }
    }

    /// A single independent queue for this movie. Text and actor navigation
    /// stay available while the images arrive, including over a slow link.
    private func loadPortraits() {
        guard let portrait, castCount > 0 else { return }
        portraitWork = Task { [weak self, castCount] in
            for index in 0..<castCount {
                guard !Task.isCancelled else { return }
                guard let data = await portrait(index), !Task.isCancelled,
                      let image = await Self.thumbnail(data) else { continue }
                guard !Task.isCancelled else { return }
                self?.portraits[index] = image
            }
        }
    }

    nonisolated private static func thumbnail(_ data: Data) async -> CGImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceShouldCacheImmediately: true,
            kCGImageSourceThumbnailMaxPixelSize: 108,
        ]
        return CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
    }
}
