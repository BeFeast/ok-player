import AppKit

extension RemoteControl {
    /// The session reported a batch and the player shows it already.
    func sessionChanged(_ batch: EventBatch) {
        playerChanged(replaced: batch.events.contains { event in
            guard case .snapshotChanged(let changes) = event else { return false }
            return changes.contains { if case .source = $0 { return true } else { return false } }
        })
    }
}

extension RemoteHostState {
    /// The session's part of the state. An album that plays beside it replaces the
    /// media, and a failure card is an error with its own sentence.
    init(snapshot: SessionSnapshot, display: StatusDisplay, title: String?) {
        self.title = title
        media = snapshot.source?.location
        position = snapshot.timePos.flatMap { $0.isFinite ? max(0, $0) : nil } ?? 0
        duration = snapshot.duration.flatMap { $0.isFinite && $0 > 0 ? $0 : nil }
        setVolume(snapshot)
        switch snapshot.status {
        case .idle: status = .idle
        case .opening: status = .opening
        case .playing: status = .playing
        case .paused: status = .paused
        case .ended: status = .ended
        }
        if snapshot.source == nil { status = .idle }
        switch display {
        case .urlOpening: status = .opening
        case .failure(let card): fail(card.message)
        case .shellFailure(let text): fail(text)
        case .clear, .progress: break
        }
        canSeek = duration != nil && (status == .playing || status == .paused)
        if status == .idle { self.title = nil; media = nil }
    }

    /// Muting is a level of 0 % here; libmpv's own flag leaves the level alone.
    mutating func setVolume(_ snapshot: SessionSnapshot) {
        let level = snapshot.volume.flatMap { $0.isFinite ? min(100, max(0, $0)) : nil }
        volume = level ?? 100
        muted = snapshot.mute || level == 0
    }

    /// The explanation the failure card shows, unless it quotes an address.
    private mutating func fail(_ text: String) {
        status = .error
        let line = text.split(whereSeparator: \.isNewline).first.map { $0.trimmingCharacters(in: .whitespaces) } ?? ""
        message = line.isEmpty || line.contains("://") ? RemoteControl.openFailure : line
    }
}

/// Phones drive the player along the paths its own controls take.
extension PlayerApp: RemotePlayer {
    /// Whether this is the user's own player and not a check that must stay on this Mac.
    private var isTrial: Bool { verification != nil || smoke || PlayerUpdates.restartedFixture != nil }

    /// `options` stands in for the app's own choice in tests.
    func connectRemoteControl(_ config: SessionConfig, options: RemoteControl.Options? = nil) {
        remote.player = self
        remote.presentPairing = { [weak self] prompt, cancel in
            guard let self else { return nil }
            let panel = RemotePairingPanel(prompt, onCancel: cancel)
            if let window, remotePresentsWindows {
                showWindowForPhone()
                panel.present(over: window)
            }
            return panel
        }
        // Screenshots of the hosted checks are kept: they never show this Mac's network.
        if isTrial { remote.addresses = { ["192.168.0.10"] } }
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        remote.connect(configDirectory: URL(fileURLWithPath: config.configDir, isDirectory: true),
                       cacheDirectory: URL(fileURLWithPath: config.cacheDir, isDirectory: true),
                       version: version ?? "0.0.0", options: options ?? (isTrial ? .loopback : RemoteControl.Options()))
    }

    var remoteOpenCount: UInt64 { navigation.openCount }
    var remoteTrack: ObjectIdentifier? { jellyfinLibrary.musicTrack.map { ObjectIdentifier($0) } }

    var remoteArtwork: RemoteArtworkImage? {
        if jellyfinLibrary.musicTrack != nil {
            guard let album = jellyfinLibrary.musicAlbum, let poster = jellyfinLibrary.posters[album.id] else { return nil }
            return RemoteArtworkImage(id: ObjectIdentifier(poster)) {
                poster.cgImage(forProposedRect: nil, context: nil, hints: nil)
            }
        }
        guard let shown = remoteItemArtwork, shown.source == client?.store.snapshot.source else { return nil }
        return RemoteArtworkImage(id: ObjectIdentifier(shown.image)) { shown.image }
    }

    func remoteState() -> RemoteHostState {
        guard let client else { return RemoteHostState() }
        let snapshot = client.store.snapshot
        var state: RemoteHostState
        if let track = jellyfinLibrary.musicTrack {
            state = RemoteHostState()
            state.status = jellyfinLibrary.musicPaused ? .paused : .playing
            state.title = track.title
            state.position = jellyfinLibrary.musicPosition
            state.duration = track.duration
            state.canSeek = track.duration != nil
            state.canNext = jellyfinLibrary.canStepMusic(.next)
            state.canPrevious = jellyfinLibrary.canStepMusic(.previous)
            state.setVolume(snapshot)
        } else {
            // A guest queue can outlive the Private Session it was opened in.
            let hidden = client.store.playlist.guest == true
            state = RemoteHostState(snapshot: snapshot, display: statusLayer.display,
                                    title: hidden ? nil : remoteTitle(snapshot))
            if hidden { state.media = nil }
            state.canNext = playlist.canStep(.next)
            state.canPrevious = playlist.canStep(.previous)
        }
        state.fullscreen = windowBehaviour?.window.isInFullscreen ?? false
        return state
    }

    /// The library knows its titles; a stream's own name is an opaque route.
    private func remoteTitle(_ snapshot: SessionSnapshot) -> String? {
        guard let source = snapshot.source else { return nil }
        if let title = jellyfinLibrary.playbackTitle(for: source) { return title.title }
        let title = NowPlayingState.displayTitle(snapshot.title, source: source)
        return title == "OK Player" ? nil : title
    }

    @discardableResult
    func run(_ command: PhoneCommand) -> Bool {
        switch command {
        case .play: return carryOut(.play)
        case .pause: return carryOut(.pause)
        case .toggle: return carryOut(.togglePlayPause)
        case .stop: return carryOut(.stop)
        case .next: return carryOut(.nextTrack)
        case .previous: return carryOut(.previousTrack)
        case .seek(let seconds): return carryOut(.changePlaybackPosition(seconds: seconds))
        case .skip(let seconds):
            return carryOut(seconds < 0 ? .skipBackward(seconds: -seconds) : .skipForward(seconds: seconds))
        case .volume(let level):
            guard let client, level.isFinite else { return false }
            client.dispatch(.setVolume(volume: min(100, max(0, level))))
            if client.store.snapshot.mute { client.dispatch(.setMute(muted: false)) }
            return true
        case .mute(let muted):
            guard let client else { return false }
            var now = RemoteHostState()
            now.setVolume(client.store.snapshot)
            if now.muted != muted { client.dispatch(.toggleMute) }
            return true
        case .fullscreen(let fullscreen):
            guard let windowBehaviour, windowBehaviour.window.isInFullscreen != fullscreen else { return false }
            return windowBehaviour.perform(.toggleFullscreen)
        // This player names neither its tracks nor that button to a phone yet.
        case .track, .skipIntro: return false
        }
    }

    /// The routes of the media keys: an album owns the transport while it plays.
    private func carryOut(_ command: RemoteCommand) -> Bool {
        let route = RemoteCommandMapping.route(command)
        if jellyfinLibrary.musicTrack != nil { return jellyfinLibrary.runMusicTransport(route) != nil }
        switch route {
        case .session(let command):
            guard let client else { return false }
            return RemoteCommandMapping.status(client.dispatch(command)) == .success
        case .playlist(let step):
            guard playlist.canStep(step) else { return false }
            return RemoteCommandMapping.status(playlist.step(step)) == .success
        case .refused:
            return false
        }
    }

    func play(_ request: PhonePlay, wanted: @escaping () -> Bool, failed: @escaping (String) -> Void) {
        switch request.media.source {
        case .jellyfin:
            guard let item = request.media.item else { failed(RemoteControl.openFailure); return }
            // Something the user opens on the Mac meanwhile is newer than this choice.
            let opens = navigation.openCount
            jellyfinLibrary.playChosen(item, fromStart: !request.resume, wanted: { [weak self] in
                wanted() && self?.navigation.openCount == opens
            }, failed: failed) { [weak self] source, start in
                guard let self else { return }
                openForPhone(source, resumeFrom: start, failed: failed)
                // A page that is not on screen is not left either, so forget its selection here.
                if jellyfinHost?.superview == nil { jellyfinLibrary.dismiss() }
            }
        case .youtube:
            switch planOpenURL(request.media.url ?? "") {
            case .playDirect(let url), .playResolved(let url):
                openForPhone(MediaSource(kind: .url, location: url), resumeFrom: request.resume ? nil : 0, failed: failed)
            case .toolingMissing(_, let message), .invalid(let message):
                failed(message)
            }
        }
    }

    private func openForPhone(_ source: MediaSource, resumeFrom: Double?, failed: (String) -> Void) {
        switch play(source, resumeFrom: resumeFrom) {
        case .rejected(_, let message)?, .failed(_, let message)?: failed(message)
        case nil: failed("The player is closing.")
        default:
            phoneStart = source
            osc.noteActivity()
            if remotePresentsWindows { showWindowForPhone() }
        }
    }

    /// A paused player stays paused across an open, and nobody sits at its controls. The
    /// session takes a resume only once the source has loaded.
    func startPhoneChoice() {
        guard let phoneStart, let snapshot = client?.store.snapshot, snapshot.source == phoneStart else { return }
        if snapshot.status == .playing { self.phoneStart = nil }
        if snapshot.status == .paused { client?.dispatch(.setPaused(paused: false)) }
    }

    /// Bring the video back on screen without taking the keyboard from the app in front.
    private func showWindowForPhone() {
        guard let window, !shuttingDown else { return }
        if NSApp.isHidden { NSApp.unhideWithoutActivation() }
        if window.isMiniaturized { window.deminiaturize(nil) } else if !window.isVisible { window.orderFront(nil) }
    }

    func shareLibrary(with server: OpaquePointer) { jellyfinLibrary.shareClient(server) }

    /// Signing in for recovery alone does not extend to feeds: Settings asks separately.
    var remoteAccountConnected: Bool { !isTrial && youTubeAccess.web.playbackAuthorized }

    func remoteCookies(_ completion: @escaping (String?) -> Void) {
        youTubeAccess.web.exportCookies { cookies in
            completion(YouTubeCookies.isSignedIn(cookies) ? RemoteJSON.encode(cookies) : nil)
        }
    }
}
