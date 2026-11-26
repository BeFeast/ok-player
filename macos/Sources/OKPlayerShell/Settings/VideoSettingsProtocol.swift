import Foundation

enum PictureAdjustment: String, Codable, CaseIterable {
    case brightness, contrast, saturation, gamma

    var label: String { rawValue.capitalized }
}

enum VideoSettingsEdit: Codable, Equatable {
    case setHardwareDecode(enabled: Bool)
    case setPictureAdjustment(adjustment: PictureAdjustment, value: Double)
}

struct VideoSettingsView: Codable, Equatable {
    struct Adjustments: Codable, Equatable {
        let brightness: Double
        let contrast: Double
        let saturation: Double
        let gamma: Double

        subscript(_ adjustment: PictureAdjustment) -> Double {
            switch adjustment {
            case .brightness: brightness
            case .contrast: contrast
            case .saturation: saturation
            case .gamma: gamma
            }
        }
    }

    let hardwareDecodeEnabled: Bool
    let hardwareDecodeEditable: Bool
    let requestedDecoder: String
    let effectiveDecoder: String?
    let sourceDynamicRange: String?
    let hdrHandling: String
    let hdrDetail: String
    let adjustments: Adjustments
    let adjustmentMinimum: Double
    let adjustmentMaximum: Double
    let hasVideo: Bool

    var effectiveDecoderLabel: String {
        guard hasVideo else { return "No video" }
        guard let effectiveDecoder, !effectiveDecoder.isEmpty else { return "Unknown" }
        return effectiveDecoder == "no" ? "Software" : effectiveDecoder
    }
}
