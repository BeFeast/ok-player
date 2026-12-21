import COKPCore
import Foundation

struct FeedbackVideo: Codable, Sendable {
    var kind: String
    var size: UInt64
    var digest: [UInt8]
    // Only the picker supplies a path. The core does not persist or return it.
    var source: String? = nil
}

struct FeedbackReport: Codable {
    enum Kind: String, Codable { case bug, feature }

    struct Metadata: Codable {
        var version: String
        var build: String
        var source: String
        var os: String
        var osVersion: String
        var arch: String
        var channel: String
    }

    struct Diagnostics: Codable {
        var playback: String
        var fullscreen: Bool
        var width: Int
        var height: Int
    }

    var text: String
    var kind: Kind
    var reporterName: String
    var meta: Metadata
    var diagnostics: Diagnostics?
    var screenshot: Data?
    var extraScreenshots: [Data]? = nil
    var video: FeedbackVideo? = nil
}

struct FeedbackProgress: Codable, Equatable, Sendable {
    enum Stage: String, Codable, Equatable, Sendable {
        case received
        case inProgress = "in-progress"
        case available
        case verified
        case returned
    }

    var issueNumber: UInt64
    var state: Stage
    var revision: UInt32
    var version: String?
}

struct FeedbackForm: Decodable {
    struct Draft: Decodable {
        var token: String
        var report: FeedbackReport
        var message: String
    }

    var history: [FeedbackProgress]
    var privacy: String
    var reporterName: String
    var draft: Draft?

    init(history: [FeedbackProgress] = [], privacy: String, reporterName: String, draft: Draft?) {
        self.history = history
        self.privacy = privacy
        self.reporterName = reporterName
        self.draft = draft
    }

    private enum CodingKeys: String, CodingKey {
        case history, privacy, reporterName, draft
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        history = try container.decodeIfPresent([FeedbackProgress].self, forKey: .history) ?? []
        privacy = try container.decode(String.self, forKey: .privacy)
        reporterName = try container.decode(String.self, forKey: .reporterName)
        draft = try container.decodeIfPresent(Draft.self, forKey: .draft)
    }
}

struct FeedbackIssue: Decodable {
    var issueNumber: UInt64
    var issueUrl: URL
    var historyWarning: String?
}

protocol FeedbackService: Sendable {
    func form() throws -> FeedbackForm
    func selectVideo(_ url: URL) throws -> FeedbackVideo
    func detachVideo(_ token: String) throws -> String
    func discard(_ token: String) throws
    func submit(_ report: FeedbackReport, token: String?) throws -> FeedbackIssue
    func refresh(issue: UInt64) throws -> FeedbackProgress
    func answer(_ shown: FeedbackProgress, fixed: Bool) throws -> FeedbackProgress
    func forget(issue: UInt64) throws
    func releasesSeen(_ shown: [FeedbackProgress]) throws
}

// Keep the throwing work off the UI queue. Only a saved draft needs a new
// token when its private copy is removed.
enum FeedbackVideoChange: Sendable {
    case attached(FeedbackVideo)
    case removed(String?)
    case failed(String)

    static func perform(service: FeedbackService, url: URL?, token: String?) -> Self {
        do {
            if let url { return .attached(try service.selectVideo(url)) }
            guard let token else { return .removed(nil) }
            return .removed(try service.detachVideo(token))
        } catch {
            return .failed(error.localizedDescription)
        }
    }
}

struct FeedbackClient: FeedbackService, Sendable {
    let directory: String
    var testPort: UInt16 = 0

    struct Failure: LocalizedError {
        var message: String
        var retryToken: String? = nil
        var errorDescription: String? { message }
    }

    private struct Response<Value: Decodable>: Decodable {
        let value: Value?
        let error: String?
        let retryToken: String?
    }

    private struct Submission: Encodable {
        let token: String?
        let report: FeedbackReport
    }

    func form() throws -> FeedbackForm {
        try decode(okp_feedback_form(directory, testPort))
    }

    func selectVideo(_ url: URL) throws -> FeedbackVideo {
        guard url.isFileURL, url.host == nil || url.host == "" || url.host == "localhost" else {
            throw Failure(message: "Choose a local recording.")
        }
        var video: FeedbackVideo = try decode(okp_feedback_select_video(url.path))
        video.source = url.path
        return video
    }

    func detachVideo(_ token: String) throws -> String {
        try decode(okp_feedback_detach_video(directory, testPort, token))
    }

    func discard(_ token: String) throws {
        let _: Bool = try decode(okp_feedback_discard(directory, testPort, token))
    }

    func submit(_ report: FeedbackReport, token: String?) throws -> FeedbackIssue {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        let data = try encoder.encode(Submission(token: token, report: report))
        let input = String(decoding: data, as: UTF8.self)
        return try decode(okp_feedback_submit(directory, testPort, input))
    }

    func releaseNotices() throws -> [FeedbackProgress] {
        try decode(okp_feedback_release_notices(directory, testPort))
    }

    func releasesSeen(_ shown: [FeedbackProgress]) throws {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        let input = String(decoding: try encoder.encode(shown), as: UTF8.self)
        let _: Bool = try decode(okp_feedback_releases_seen(directory, testPort, input))
    }

    func refresh(issue: UInt64) throws -> FeedbackProgress {
        try decode(okp_feedback_refresh(directory, testPort, issue))
    }

    func answer(_ shown: FeedbackProgress, fixed: Bool) throws -> FeedbackProgress {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        let data = try encoder.encode(shown)
        let input = String(decoding: data, as: UTF8.self)
        return try decode(okp_feedback_answer(directory, testPort, input, fixed))
    }

    func forget(issue: UInt64) throws {
        let _: Bool = try decode(okp_feedback_forget(directory, testPort, issue))
    }

    private func decode<Value: Decodable>(_ pointer: UnsafeMutablePointer<CChar>?) throws -> Value {
        guard let pointer else { throw Failure(message: "Could not read feedback.") }
        defer { okp_feedback_free(pointer) }
        let data = Data(bytes: pointer, count: strlen(pointer))
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let response = try decoder.decode(Response<Value>.self, from: data)
        guard let value = response.value else {
            throw Failure(message: response.error ?? "Could not read feedback.", retryToken: response.retryToken)
        }
        return value
    }
}
