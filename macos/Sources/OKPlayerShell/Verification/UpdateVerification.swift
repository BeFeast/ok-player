import AppKit

extension VerifyRun {
    func performUpdateStep(_ step: VerificationScenario.Step) async throws {
        guard step.action == .checkUpdate, let name = step.name else {
            throw VerifyError("Missing signed-update checkpoint.")
        }
        let updates = app.settings.updates
        try configureUpdateFixture(allowsInstall: true)
        app.settings.show(page: .updates, rememberFrame: false)
        guard let window = app.settings.window else { throw VerifyError("Updates Settings did not open.") }
        guard window.selectedPage == .updates else { throw VerifyError("The Updates rail did not select its page.") }
        window.displayIfNeeded()

        let check = try updateButton("Check for Updates", in: window)
        guard check.isEnabled else { throw VerifyError("The packaged updater is unavailable.") }
        guard updates.view.preferences.mode == .background else {
            throw VerifyError("The update fixture did not start in Background mode.")
        }
        check.performClick(nil)
        // Background mode downloads and verifies the offer on its own, then waits for Restart Now.
        try await wait("signed update response", timeout: 85) {
            updates.view.lastCheck != nil && updates.view.canCheck
        }
        try await captureUpdateWindow(window, name: name)
        let installActions = ["Restart Now", "Download Update"]
        if options.negativeControl {
            guard updates.view.offer == nil,
                  updates.view.problem?.contains("Update signature could not be verified") == true,
                  updateControl(NSButton.self, in: window.contentView, where: { installActions.contains($0.title) }) == nil else {
                throw VerifyError("A bad manifest signature was not refused.")
            }
            return
        }
        if ProcessInfo.processInfo.environment["OKP_VERIFY_UPDATE_WRONG_CERTIFICATE"] == "1",
           updates.view.phase == .installFailed,
           updates.view.problem?.contains("does not satisfy the installed code-signing requirement") == true {
            return
        }
        guard let offer = updates.view.offer, offer.build != updates.view.build,
              updates.view.phase == .ready,
              let install = try? updateButton("Restart Now", in: window), install.isEnabled else {
            throw VerifyError(updates.view.problem ?? "No newer signed build was staged for restart.")
        }
        let verdict: [String: Any] = [
            "status": "passed", "control": options.control, "appearance": options.appearance,
            "source_sha": Bundle.main.object(forInfoDictionaryKey: "OKPSourceSHA") as? String ?? "",
            "pid": getpid(), "checkpoints": observations, "assertion_failures": [],
            "staged_build": offer.build, "staged_sha256": offer.sha256,
        ]
        switch ProcessInfo.processInfo.environment["OKP_VERIFY_UPDATE_CONTROL"] ?? "update" {
        case let leave where leave == "quit-before-restart" || leave == "crash-before-restart":
            // Leave with the update staged and Restart Now never clicked. The host checks
            // that the ordinary quit installed the update without opening anything, and that
            // the crash left the installed app unchanged. No stage stays in either case.
            var record = verdict
            record["left_before_restart"] = leave
            try options.write(record)
            if leave == "crash-before-restart" { kill(getpid(), SIGKILL) }
            NSApp.terminate(nil)
            try await wait("ordinary quit", timeout: 30) { false }
            return
        case "withdrawn":
            // The channel withdraws the staged build after Ready: Restart Now must
            // re-check, refuse to install and keep the player open.
            try await signalUpdateFixture("withdraw")
            updates.willRelaunch = { [self] in failures.append("updates_withdrawn:relaunched") }
            install.performClick(nil)
            try await wait("the withdrawn release", timeout: 60) { updates.view.phase == .current }
            guard updates.view.offer == nil, !updates.view.canRestart,
                  updateControl(NSButton.self, in: window.contentView, where: { $0.title == "Restart Now" }) == nil else {
                throw VerifyError("A withdrawn staged build still offered Restart Now.")
            }
            return
        default:
            break
        }
        updates.willRelaunch = { [self] in try? options.write(verdict) }
        install.performClick(nil)
        try await wait("signed ZIP installer", timeout: 85) {
            updates.view.phase == .installFailed
        }
        throw VerifyError(updates.view.problem ?? "The staged build did not relaunch.")
    }

    func performUpdatesRouteStep(_ step: VerificationScenario.Step) async throws {
        let updates = app.settings.updates
        if step.action == .updatesRoute {
            try configureUpdateFixture(allowsInstall: false)
            app.settings.show(page: .appearance, rememberFrame: false)
        }
        guard let window = app.settings.window else { throw VerifyError("Settings did not open.") }
        switch step.action {
        case .updatesRoute:
            guard let rail = window.railButtons.first(where: { $0.page == .updates }) else {
                throw VerifyError("Settings has no Updates destination.")
            }
            rail.performClick(nil)
            try requireUpdatePage(window)
            window.navigate(to: .appearance)
            window.searchField.stringValue = "Open Releases"
            window.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: window.searchField))
            guard let result = window.resultButtons.first(where: { $0.page == .updates }) else {
                throw VerifyError("Search did not find the Open Releases action.")
            }
            if options.control == "updates_search_route_disabled" { result.action = nil }
            result.performClick(nil)
            if window.selectedPage != .updates {
                failures.append("settings_updates_route:search_route")
                window.navigate(to: .updates)
            }
            try requireUpdatePage(window)
            let initialSize = window.contentView?.bounds.size
            window.setContentSize(window.contentMinSize)
            let releases = try updateButton("Open Releases", in: window)
            window.contentView?.layoutSubtreeIfNeeded()
            releases.scrollToVisible(releases.bounds)
            guard releases.visibleRect.insetBy(dx: -1, dy: -1).contains(releases.bounds) else {
                throw VerifyError("Open Releases is unreachable at the minimum Settings size.")
            }
            let opened = try openUpdateLink("Open Releases", in: window)
            guard opened.absoluteString == "https://github.com/BeFeast/ok-player/releases" else {
                throw VerifyError("Open Releases did not lead to the project releases.")
            }
            if let initialSize { window.setContentSize(initialSize) }
        case .updatesStartCheck:
            try selectUpdateChannel(.stable, in: window)
            let check = try updateButton("Check for Updates", in: window)
            guard updates.view.phase == .checking, !check.isEnabled else {
                throw VerifyError("Settings did not show the in-progress stable check.")
            }
            try requireUpdateText("Checking for updates…", in: window)
        case .updatesFinishCheck:
            try await signalUpdateFixture("release-current")
            try await wait("the signed current release") { updates.view.phase == .current }
            try requireUpdateText("You’re up to date on this channel.", in: window)
            guard updates.view.lastCheck != nil, updates.view.downloadUrl == nil else {
                throw VerifyError("The current release showed a download or omitted the check timestamp.")
            }
        case .updatesOffer:
            try selectUpdateChannel(.beta, in: window)
            try await wait("the signed newer ZIP") { updates.view.phase == .available }
            try requireUpdateText("An update is available.", in: window)
            let opened = try openUpdateLink("Open Download", in: window)
            guard let offer = updates.view.offer, offer.build != updates.view.build,
                  opened.host == "127.0.0.1", opened.port == updates.view.feedUrl?.port,
                  opened.path == "/ok-player/macos/builds/\(offer.build)/ok-player-macos-arm64.zip",
                  updateControl(NSButton.self, in: window.contentView, where: {
                      $0.title == "Download Update" || $0.title == "Restart Now"
                  }) == nil
            else { throw VerifyError("The relocated ZIP advertised the wrong delivery action.") }
        case .updatesSkip:
            try updateButton("Skip This Build", in: window).performClick(nil)
            guard updates.view.phase == .skipped else { throw VerifyError("Skip did not mark the build.") }
            try updateButton("Check for Updates", in: window).performClick(nil)
            try await wait("the skipped build after rechecking") { updates.view.phase == .skipped }
            try requireUpdateText("You skipped this build. You can still download it.", in: window)
            _ = try updateButton("Open Download", in: window)
        case .updatesOffline:
            try await signalUpdateFixture("offline")
            try updateButton("Check for Updates", in: window).performClick(nil)
            try await wait("the offline update failure") { updates.view.phase == .checkFailed }
            guard let problem = updates.view.problem, problem.hasPrefix("Could not check for updates."),
                  updates.view.offer == nil, updates.view.downloadUrl == nil else {
                throw VerifyError("An offline check left a stale offer or reported the build as current.")
            }
            try requireUpdateText(problem, in: window)
        case .updatesAbout:
            try requireUpdatePage(window)
            window.aboutButton.performClick(nil)
            guard let about = window.aboutPane?.diagnostics,
                  let running = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String,
                  about.version == updates.view.version,
                  about.app.first(where: { $0.name == "Build" })?.value == running,
                  updates.view.build == running,
                  let releaseChannel = Bundle.main.object(forInfoDictionaryKey: "OKPReleaseChannel") as? String,
                  about.app.first(where: { $0.name == "Channel" })?.value == releaseChannel,
                  about.app.first(where: { $0.name == "Update channel" })?.value == "Beta",
                  about.host.first(where: { $0.name == "Install" })?.value == updates.view.installKind,
                  updates.view.installKind == "Relocated ZIP preview" else {
                throw VerifyError("About and Updates disagree on the running ZIP.")
            }
        case .capture:
            guard let name = step.name else { throw VerifyError("Missing Updates checkpoint name.") }
            let matches: Bool
            switch step.expect {
            case .updatesChecking: matches = updates.view.phase == .checking
            case .updatesCurrent: matches = updates.view.phase == .current
            case .updatesAvailable: matches = updates.view.phase == .available
            case .updatesOffline: matches = updates.view.phase == .checkFailed
            case .aboutIdentity: matches = window.selectedPage == .about
            default: matches = false
            }
            guard matches else { throw VerifyError("Wrong state for Updates checkpoint \(name).") }
            try await captureUpdateWindow(window, name: name)
        default:
            throw VerifyError("Unsupported Updates route action.")
        }
    }

    private func configureUpdateFixture(allowsInstall: Bool) throws {
        let environment = ProcessInfo.processInfo.environment
        guard let port = environment["OKP_VERIFY_UPDATE_PORT"].flatMap(UInt16.init),
              let key = environment["OKP_VERIFY_UPDATE_KEY"] else {
            throw VerifyError("Missing signed-update fixture.")
        }
        app.settings.updates.configureFixture(.init(port: port, key: key, allowsInstall: allowsInstall))
    }

    private func signalUpdateFixture(_ signal: String) async throws {
        guard let feed = app.settings.updates.view.feedUrl,
              var parts = URLComponents(url: feed, resolvingAgainstBaseURL: false),
              parts.host == "127.0.0.1" else { throw VerifyError("Updates fixture is not on loopback.") }
        parts.path = "/fixture/\(signal)"
        guard let url = parts.url else { throw VerifyError("Invalid Updates fixture signal URL.") }
        let (_, response) = try await URLSession.shared.data(for: URLRequest(url: url, timeoutInterval: 5))
        guard (response as? HTTPURLResponse)?.statusCode == 200 else {
            throw VerifyError("Updates fixture did not acknowledge \(signal).")
        }
    }

    private func requireUpdatePage(_ window: SettingsWindow) throws {
        let updates = app.settings.updates.view
        guard window.selectedPage == .updates else { throw VerifyError("Settings did not select Updates.") }
        guard let feed = updates.feedUrl else { throw VerifyError("The update feed is unavailable.") }
        try requireUpdateText(updates.installKind, in: window)
        try requireUpdateText("\(updates.version) · Build \(updates.build)", in: window)
        try requireUpdateText(feed.absoluteString, in: window)
    }

    private func requireUpdateText(_ text: String, in window: SettingsWindow) throws {
        guard updateControl(NSTextField.self, in: window.contentView, where: { $0.stringValue == text }) != nil else {
            throw VerifyError("Missing Updates status: \(text)")
        }
    }

    private func selectUpdateChannel(_ channel: ZipUpdateChannel, in window: SettingsWindow) throws {
        guard let control = updateControl(NSSegmentedControl.self, in: window.contentView, where: {
            $0.segmentCount == 2 && $0.label(forSegment: 0) == "Beta"
        }), control.isEnabled, let action = control.action else {
            throw VerifyError("The update channel is unavailable.")
        }
        control.selectedSegment = channel == .beta ? 0 : 1
        NSApp.sendAction(action, to: control.target, from: control)
    }

    private func openUpdateLink(_ title: String, in window: SettingsWindow) throws -> URL {
        let original = window.openUpdateURL
        defer { window.openUpdateURL = original }
        var opened: URL?
        window.openUpdateURL = { opened = $0 }
        try updateButton(title, in: window).performClick(nil)
        guard let opened else { throw VerifyError("\(title) did not open a URL.") }
        return opened
    }

    private func updateButton(_ title: String, in window: SettingsWindow) throws -> NSButton {
        guard let button = updateControl(NSButton.self, in: window.contentView, where: { $0.title == title }) else {
            throw VerifyError("Missing Updates button: \(title)")
        }
        return button
    }

    private func updateControl<T: NSView>(_ type: T.Type, in view: NSView?,
                                          where matches: (T) -> Bool) -> T? {
        guard let view else { return nil }
        if let control = view as? T, matches(control) { return control }
        for child in view.subviews {
            if let control = updateControl(type, in: child, where: matches) { return control }
        }
        return nil
    }

    private func captureUpdateWindow(_ window: SettingsWindow, name: String) async throws {
        window.appearance = NSAppearance(named: options.appearance == "dark" ? .darkAqua : .aqua)
        window.contentView?.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
        let appearance: NSAppearance.Name = options.appearance == "dark" ? .darkAqua : .aqua
        guard window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == appearance else {
            throw VerifyError("Updates page did not show the requested appearance.")
        }
        let mode = try await captureSettingsImage(window, name: name)
        observations.append(["name": name, "png": "\(name).png", "capture": mode,
                             "effective_appearance": appearance.rawValue])
    }
}
