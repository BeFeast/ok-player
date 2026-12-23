import AppKit

@MainActor
extension VerifyRun {
    /// `remote-control-settings`: Settings → Integration → Remote Control with a phone on
    /// loopback. The verifier's server listens on 127.0.0.1 and is never announced.
    func performRemoteControlStep(_ step: VerificationScenario.Step) async throws {
        switch step.action {
        case .remoteControlOpen:
            app.settings.show(page: .integration, rememberFrame: false)
            try await wait("Settings → Integration shows the Remote Control card", timeout: 8) {
                self.app.settings.window?.isVisible == true && self.app.settings.window?.remotePane != nil
            }
            let pane = try remotePane()
            if pane.enabledSwitch.state != .off || app.remote.running || !pane.removeButtons.isEmpty
                || !pane.statusLabel.stringValue.contains("only in a network you trust") {
                recordRemoteControlFailure("remote_control:off_by_default")
            }

        case .remoteControlEnable:
            let pane = try remotePane()
            // The negative control leaves the switch in place and takes its action away.
            if options.control == "remote_control_switch_disabled" { pane.enabledSwitch.target = nil }
            pane.enabledSwitch.performClick(nil)
            let started = try await waitUntil(timeout: 4) { self.app.remote.running }
            if !started || remoteSettingsDocument()["enabled"] as? Bool != true {
                recordRemoteControlFailure("remote_control:switch_starts_server")
            }

        case .remoteControlPair:
            guard let phone = remotePhone else { return }
            let pane = try remotePane()
            let asked = await phone.post("/v1/pair", ["client_id": UUID().uuidString.lowercased(),
                                                      "client_name": "Verifier Phone"])
            try await wait("the pairing code shows over the player") { self.pairingPanel != nil }
            guard let asked, asked.status == 202, let pairing = asked["pairing_id"], let panel = pairingPanel else {
                throw VerifyError("The player did not start pairing")
            }
            if NSApp.keyWindow === panel.window || !panel.introLabel.stringValue.contains("“Verifier Phone”") {
                recordRemoteControlFailure("remote_control:pairing_panel")
            }
            let code = panel.codeLabel.stringValue.filter(\.isNumber)
            let paired = await phone.post("/v1/pair/confirm", ["pairing_id": pairing, "code": code])
            try await wait("the code goes away and the phone is listed") {
                self.pairingPanel == nil && pane.removeButtons.count == 1
            }
            remoteToken = paired?["token"] ?? ""
            let state = await LoopbackPhone(port: phone.port, token: remoteToken).get("/v1/state")
            if state?.status != 200 || state?["status"] != "idle" {
                recordRemoteControlFailure("remote_control:paired_phone_reads_state")
            }

        case .remoteControlRemove:
            guard let phone = remotePhone else { return }
            let pane = try remotePane()
            pane.removeButtons.values.first?.performClick(nil)
            try await wait("the phone is gone from the list") { pane.removeButtons.isEmpty }
            let refused = await LoopbackPhone(port: phone.port, token: remoteToken).get("/v1/state")
            if refused?.status != 401 { recordRemoteControlFailure("remote_control:removed_phone_loses_access") }
            pane.enabledSwitch.performClick(nil)
            try await wait("the server stops") { !self.app.remote.running }
            let gone = await phone.get("/v1/info")
            if gone != nil || remoteSettingsDocument()["enabled"] != nil {
                recordRemoteControlFailure("remote_control:switch_stops_server")
            }

        case .capture:
            guard let name = step.name, step.expect == .remoteControl else {
                throw VerifyError("Missing remote control capture name or expectation")
            }
            guard let settingsWindow = app.settings.window, settingsWindow.isVisible else {
                throw VerifyError("Settings window not visible for \(name)")
            }
            let pane = try remotePane()
            settingsWindow.contentView?.layoutSubtreeIfNeeded()
            settingsWindow.sectionsButton.reveal(pane)
            settingsWindow.contentView?.layoutSubtreeIfNeeded()
            settingsWindow.displayIfNeeded()
            let mode = try await captureSettingsImage(settingsWindow, name: name)
            observations.append([
                "name": name, "png": "\(name).png", "capture": mode, "appearance": options.appearance,
                "window_id": settingsWindow.windowNumber, "render_scale": 2,
                "remote_control_phones": pane.removeButtons.count,
            ])
            print("OKP_VERIFY captured \(name) via \(mode)")

        default:
            throw VerifyError("Unsupported remote control step \(step.action.rawValue)")
        }
    }

    private func remotePane() throws -> RemoteSettingsPane {
        guard let pane = app.settings.window?.remotePane else {
            throw VerifyError("The Remote Control card is not shown")
        }
        return pane
    }

    /// `nil` once the server did not start, which the enabling step reports.
    private var remotePhone: LoopbackPhone? { app.remote.port.map { LoopbackPhone(port: $0) } }

    private var pairingPanel: RemotePairingPanel? { app.remote.pairingPanel as? RemotePairingPanel }

    private func remoteSettingsDocument() -> [String: Any] {
        let file = options.profile.appendingPathComponent("config/settings.json")
        guard let data = try? Data(contentsOf: file),
              let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return [:] }
        return root["remote_control"] as? [String: Any] ?? [:]
    }

    private func recordRemoteControlFailure(_ code: String) {
        if !failures.contains(code) { failures.append(code) }
    }
}
