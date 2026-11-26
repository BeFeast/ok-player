import Foundation

enum AudioSettingsAction: Codable, Equatable {
    case setDevice(device: String)
    case setNormalization(enabled: Bool)
    case setDownmix(enabled: Bool)
    case setLanguage(language: String)
    case setDelay(seconds: Double)
}

struct AudioDeviceRow: Codable, Equatable {
    let id: String
    let label: String
}

struct AudioSettingsView: Codable, Equatable {
    let devices: [AudioDeviceRow]
    let preferredDevice: String
    let selectedDevice: String?
    let deviceProblem: String?
    let normalization: Bool?
    let normalizationRequiresTags: Bool
    let downmix: Bool?
    let outputChannels: Int?
    let preferredLanguage: String
    let defaultVolume: Double
    let volume: Double?
    let maxVolume: Double
    let delay: Double?
    let tracks: [TrackChoice]

    static let empty = AudioSettingsView(devices: [], preferredDevice: "auto", selectedDevice: nil,
                                        deviceProblem: nil, normalization: nil,
                                        normalizationRequiresTags: false, downmix: nil,
                                        outputChannels: nil, preferredLanguage: "", defaultVolume: 100,
                                        volume: nil, maxVolume: 130, delay: nil, tracks: [])
}
