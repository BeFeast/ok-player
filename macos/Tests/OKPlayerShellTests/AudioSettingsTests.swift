import AppKit
import XCTest
@testable import OKPlayerShell

final class AudioSettingsTests: XCTestCase {
    static let fixtures = [
        "audio_settings/command-delay.json", "audio_settings/query.json",
        "audio_settings/reply.json", "audio_settings/event.json",
    ]

    func testHostedAudioVerificationRecognizesTheNegativeControl() throws {
        let arguments = [
            "--verify-scenario=settings-audio.json", "--verify-fixture=audio-settings.mkv",
            "--verify-output=evidence", "--verify-profile=profile", "--verify-appearance=dark",
        ]
        XCTAssertEqual(try XCTUnwrap(VerificationOptions(arguments: arguments)).control, "none")
        XCTAssertEqual(try XCTUnwrap(VerificationOptions(
            arguments: arguments + ["--verify-negative-control"]
        )).control, "audio_normalization_command_ignored")
    }

    func testSharedAudioSettingsDocuments() throws {
        let query = QueryEnvelope(query: .audioSettings)
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, "audio_settings/query.json"), query)
        XCTAssertEqual(try GoldenFixtures.encodedObject(query), try GoldenFixtures.object("audio_settings/query.json"))
        let command = CommandEnvelope(command: .audioSettings(action: .setDelay(seconds: -0.125)))
        XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, "audio_settings/command-delay.json"), command)
        XCTAssertEqual(try GoldenFixtures.encodedObject(command),
                       try GoldenFixtures.object("audio_settings/command-delay.json"))
        XCTAssertEqual(try GoldenFixtures.decode(EventBatch.self, "audio_settings/event.json").events,
                       [.audioSettingsChanged])

        let reply = try GoldenFixtures.decode(QueryReply.self, "audio_settings/reply.json")
        guard case .audioSettings(let audio) = reply.result else { return XCTFail("Missing Audio settings") }
        XCTAssertEqual(audio.selectedDevice, "auto")
        XCTAssertEqual(audio.preferredDevice, "coreaudio/test")
        XCTAssertEqual(audio.tracks.first?.id, 2)
        XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object("audio_settings/reply.json"))
    }

    @MainActor
    func testPaneRendersObservedControlsAndSendsFileLocalAndGlobalEdits() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "audio_settings/reply.json")
        guard case .audioSettings(let view) = reply.result else { return XCTFail("Missing Audio settings") }
        let pane = AudioSettingsPane(view: view)
        XCTAssertEqual(pane.devicePicker.selectedItem?.title, "System Default")
        XCTAssertEqual(pane.trackPicker.selectedItem?.title, "Surround · JPN · 5.1")
        XCTAssertEqual(pane.volumeLabel.stringValue, "116%")
        XCTAssertEqual(pane.volumeSlider.maxValue, 130)
        XCTAssertEqual(pane.delayField.stringValue, "-125")
        XCTAssertEqual(pane.outputLabel.stringValue, "2 output channels")
        XCTAssertEqual(pane.normalizationDetail.stringValue, "Levels tracks with ReplayGain tags.")

        var commands: [Command] = []
        pane.onCommand = { commands.append($0) }
        pane.devicePicker.selectItem(at: 1)
        send(pane.devicePicker)
        pane.trackPicker.selectItem(at: 0)
        send(pane.trackPicker)
        pane.normalizationSwitch.state = .off
        send(pane.normalizationSwitch)
        pane.downmixSwitch.state = .off
        send(pane.downmixSwitch)
        pane.languageField.stringValue = "eng"
        send(pane.languageField)
        pane.defaultVolumeSlider.doubleValue = 70
        send(pane.defaultVolumeSlider)
        pane.delayField.stringValue = "240"
        send(pane.delayField)
        send(pane.resetDelay)
        XCTAssertEqual(commands, [
            .audioSettings(action: .setDevice(device: "coreaudio/test")),
            .selectTrack(kind: .audio, id: 2),
            .audioSettings(action: .setNormalization(enabled: false)),
            .audioSettings(action: .setDownmix(enabled: false)),
            .audioSettings(action: .setLanguage(language: "eng")),
            .setPlaybackSettings(defaultVolume: 70),
            .audioSettings(action: .setDelay(seconds: 0.24)),
            .audioSettings(action: .setDelay(seconds: 0)),
        ])

        pane.show(view, problem: "Output unavailable")
        XCTAssertEqual(pane.devicePicker.selectedItem?.title, "System Default")
        XCTAssertEqual(pane.problemLabel.stringValue, "Output unavailable")
        pane.show(.empty, problem: nil)
        XCTAssertFalse(pane.delayField.isEnabled)
        XCTAssertFalse(pane.normalizationSwitch.isEnabled)
        XCTAssertFalse(pane.devicePicker.isEnabled)
        XCTAssertFalse(pane.trackPicker.isEnabled)
        XCTAssertTrue(pane.problemLabel.isHidden)
    }

    @MainActor
    private func send(_ control: NSControl) {
        guard let action = control.action else { return XCTFail("Audio control has no action") }
        XCTAssertTrue(NSApp.sendAction(action, to: control.target, from: control))
    }
}
