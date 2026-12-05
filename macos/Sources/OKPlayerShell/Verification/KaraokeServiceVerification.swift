import AppKit

@MainActor
extension VerifyRun {
    /// Token the harness's loopback fake accepts on `/me` (scripts/verify-macos-local.py).
    static let karaokeServiceToken = "verify-service-token-4f2a"

    /// `karaoke-service-settings`: Settings → Integration karaoke service URL and token with a
    /// connection test against the loopback fake of the karaoke service.
    func performKaraokeServiceStep(_ step: VerificationScenario.Step) async throws {
        guard let baseURL = options.httpFixture else {
            throw VerifyError("Karaoke service verification needs the loopback service", blocked: true)
        }
        let base = baseURL.absoluteString.hasSuffix("/") ? String(baseURL.absoluteString.dropLast()) : baseURL.absoluteString

        switch step.action {
        case .karaokeServiceOpen:
            app.settings.show(page: .integration, rememberFrame: false)
            try await wait("Settings → Integration shows the Karaoke Service card", timeout: 8) {
                self.app.settings.window?.isVisible == true
                    && self.app.settings.window?.selectedPage == .integration
                    && self.app.settings.window?.karaokeServicePane != nil
            }
            let pane = try karaokeServicePane()
            if pane.shownView.connection != .notSetUp || !pane.urlField.stringValue.isEmpty
                || pane.removeTokenButton.isEnabled {
                recordKaraokeServiceFailure("karaoke_service:fresh_profile_not_set_up")
            }

        case .karaokeServiceBlank:
            let pane = try karaokeServicePane()
            try await saveAndTest(pane, url: "  ", token: nil, expect: .notSetUp,
                                  message: "Karaoke service is not set up")
            if karaokeSettingsDocument()["karaoke_service_url"] != nil {
                recordKaraokeServiceFailure("karaoke_service:blank_writes_no_url")
            }

        case .karaokeServiceBadUrl:
            let pane = try karaokeServicePane()
            pane.urlField.stringValue = "karaoke.example"
            pane.saveButton.performClick(nil)
            try await wait("a URL without a scheme is refused and nothing is saved") {
                !pane.problemLabel.isHidden && pane.problemLabel.stringValue.contains("http:// or https://")
            }
            if karaokeSettingsDocument()["karaoke_service_url"] != nil || pane.shownView.serviceUrl != nil {
                recordKaraokeServiceFailure("karaoke_service:bad_url_not_saved")
            }

        case .karaokeServiceUnreachable:
            let pane = try karaokeServicePane()
            try await saveAndTest(pane, url: "http://127.0.0.1:9", token: nil, expect: .unreachable,
                                  message: "Karaoke service is unreachable")

        case .karaokeServiceUnauthorized:
            let pane = try karaokeServicePane()
            try await saveAndTest(pane, url: base + "/", token: nil, expect: .unauthorized,
                                  message: "Karaoke service refused access")
            if pane.shownView.connection == .unauthorized && !pane.detailLabel.stringValue.contains("add a service token") {
                recordKaraokeServiceFailure("karaoke_service:unauthorized_detail")
            }

        case .karaokeServiceConnected:
            let pane = try karaokeServicePane()
            try await saveAndTest(pane, url: base, token: Self.karaokeServiceToken, expect: .connected,
                                  message: "Connected · Service token")
            let document = karaokeSettingsDocument()
            if document["karaoke_service_url"] as? String != base
                || document["karaoke_service_token"] as? String != Self.karaokeServiceToken {
                recordKaraokeServiceFailure("karaoke_service:persisted_keys")
            }
            let shown = [pane.urlField.stringValue, pane.tokenField.stringValue, pane.tokenField.placeholderString ?? "",
                         pane.tokenStatusLabel.stringValue, pane.statusBadgeLabel.stringValue, pane.detailLabel.stringValue]
            if shown.contains(where: { $0.contains(Self.karaokeServiceToken) }) || !pane.tokenField.stringValue.isEmpty
                || pane.tokenStatusLabel.stringValue != "Token saved: ••••4f2a" || !pane.removeTokenButton.isEnabled {
                recordKaraokeServiceFailure("karaoke_service:token_masked")
            }
            if case .karaoke(let karaoke)? = app.client?.query(.karaoke), !karaoke.configured {
                recordKaraokeServiceFailure("karaoke_service:session_configured")
            }

        case .karaokeServiceRemoveToken:
            let pane = try karaokeServicePane()
            pane.removeTokenButton.performClick(nil)
            try await wait("the token is removed and the old test result no longer applies") {
                !pane.shownView.hasToken && pane.shownView.connection == .untested
                    && pane.tokenStatusLabel.stringValue == "No token saved" && !pane.removeTokenButton.isEnabled
            }
            let document = karaokeSettingsDocument()
            if document["karaoke_service_token"] != nil || document["karaoke_service_url"] as? String != base {
                recordKaraokeServiceFailure("karaoke_service:remove_token_persisted")
            }

        case .capture:
            guard let name = step.name, step.expect == .karaokeService else {
                throw VerifyError("Missing karaoke service capture name or expectation")
            }
            guard let settingsWindow = app.settings.window, settingsWindow.isVisible,
                  let pane = settingsWindow.karaokeServicePane else {
                throw VerifyError("Settings window not visible for \(name)")
            }
            settingsWindow.contentView?.layoutSubtreeIfNeeded()
            if let documentView = settingsWindow.content.documentView {
                let frameInDoc = documentView.convert(pane.bounds, from: pane)
                settingsWindow.content.contentView.scroll(to: NSPoint(x: 0, y: max(0, frameInDoc.minY - 24)))
                settingsWindow.content.reflectScrolledClipView(settingsWindow.content.contentView)
            }
            settingsWindow.contentView?.layoutSubtreeIfNeeded()
            settingsWindow.displayIfNeeded()
            let mode = try await captureSettingsImage(settingsWindow, name: name)
            observations.append([
                "name": name, "png": "\(name).png", "capture": mode, "appearance": options.appearance,
                "window_id": settingsWindow.windowNumber, "render_scale": 2,
                "karaoke_service_connection": pane.shownView.connection.rawValue,
                "karaoke_service_message": pane.shownView.message,
            ])
            print("OKP_VERIFY captured \(name) via \(mode)")

        default:
            throw VerifyError("Unsupported karaoke service step \(step.action.rawValue)")
        }
    }

    private func karaokeServicePane() throws -> KaraokeServiceSettingsPane {
        guard let pane = app.settings.window?.karaokeServicePane else {
            throw VerifyError("The Karaoke Service card is not shown")
        }
        return pane
    }

    /// Fill the fields, press Save, then Test Connection, and expect one honest outcome.
    private func saveAndTest(_ pane: KaraokeServiceSettingsPane, url: String, token: String?,
                             expect: KaraokeConnectionState, message: String) async throws {
        pane.urlField.stringValue = url
        pane.tokenField.stringValue = token ?? ""
        pane.saveButton.performClick(nil)
        try await wait("karaoke service settings saved") {
            pane.problemLabel.isHidden && pane.tokenField.stringValue.isEmpty
        }
        pane.testButton.performClick(nil)
        if app.settings.allowsKaraokeServiceTest {
            try await wait("connection test reports \(expect.rawValue)", timeout: 15) {
                pane.shownView.connection == expect && pane.statusBadgeLabel.stringValue == message
                    && pane.testButton.isEnabled
            }
        } else {
            try await Task.sleep(nanoseconds: 600_000_000)
            if pane.shownView.connection != expect { recordKaraokeServiceFailure("karaoke_service:test_reports_states") }
        }
    }

    /// The `lyrics` section of the verifier profile's settings.json.
    private func karaokeSettingsDocument() -> [String: Any] {
        let file = options.profile.appendingPathComponent("config").appendingPathComponent("settings.json")
        guard let data = try? Data(contentsOf: file),
              let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return [:] }
        return root["lyrics"] as? [String: Any] ?? [:]
    }

    private func recordKaraokeServiceFailure(_ code: String) {
        if !failures.contains(code) { failures.append(code) }
    }
}
