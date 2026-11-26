import Foundation

struct MediaInformation: Codable, Equatable {
    struct Section: Codable, Equatable {
        let title: String
        let rows: [Row]
    }

    struct Row: Codable, Equatable {
        let label: String
        let value: String
    }

    struct Stream: Codable, Equatable {
        let id: Int64
        let kind: TrackKind
        let selected: Bool
        let external: Bool
        let `default`: Bool
        let title: String
        let detail: String
    }

    let title: String
    let summary: [Section]
    let streams: [Section]
    let tracks: [Stream]
    let statistics: [Section]
    let clipboardText: String
}
