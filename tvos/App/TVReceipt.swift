import Foundation

/// Local, replace-only diagnostics for a development-signed app. Sampling
/// SwiftUI state also confirms that the presentation layer received the result.
struct TVReceipt: Encodable {
    private static let writer = DispatchQueue(label: "OKPlayer.TV.Receipt", qos: .utility)
    private static let launched = Date()
    let launchUTC: Date
    let recordedUTC: Date
    let state: TVConnectivity
    let playback: TVPlayback

    static func record(_ state: TVConnectivity, playback: TVPlayback) {
        let receipt = TVReceipt(launchUTC: launched, recordedUTC: Date(), state: state, playback: playback)
        writer.async {
            guard let directory = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first else { return }
            let url = directory.appendingPathComponent("OKPlayerConnectivity.json")
            let encoder = JSONEncoder()
            encoder.dateEncodingStrategy = .iso8601
            try? encoder.encode(receipt).write(to: url, options: .atomic)
        }
    }
}
