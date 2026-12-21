import Foundation

// The status documents (docs/session-abi.md, "Status surface and notices"), mirroring
// rust/crates/okp-session/src/status.rs. The golden documents in
// rust/crates/okp-session/fixtures/status pin the shape on both sides.

/// What covers the video, as the session's `status_surface` query answers it.
enum StatusSurface: Codable, Equatable {
    /// Nothing: the video, or the idle screen, shows.
    case clear
    /// A source is opening; `label` names it (`Opening film.mkv`).
    case loading(label: String)
    case urlOpening(view: UrlOpenView)
    /// Loaded media waits for libmpv's cache; `percent` is how far it has refilled
    /// towards resuming, when libmpv reports it.
    case buffering(percent: Int?, label: String)
    /// The current source did not play.
    case failed(card: FailureCard)
}

enum UrlAccessStep: String, Codable {
    case `default`
    case jsRuntime = "js_runtime"
    case alternativeClients = "alternative_clients"
    case poToken = "po_token"
    case signedIn = "signed_in"
}

enum UrlOpenStep: Codable, Equatable {
    case installingTools
    case resolve(access: UrlAccessStep)
    case gettingDirect
    case waitingForVerification
    case verificationTimedOut
    case checkingSignIn
    case openingStream
}

struct UrlOpenProgress: Codable, Equatable {
    var requestId: UInt64
    var step: UrlOpenStep
    var attempt: Int?
    var maxAttempts: Int?
    var startedAtUnixMs: UInt64
}

struct UrlOpenView: Codable, Equatable {
    var progress: UrlOpenProgress
    var label: String
    var elapsedSeconds: UInt64
    var highlight: Bool
    var title: String?
    var thumbnailUrl: String?
    var cancelLabel: String
}

/// A failed load, classified and worded by the core.
struct FailureCard: Codable, Equatable {
    var kind: FailureKind
    var title: String
    var message: String
    /// What Copy details copies: the source and a short reason.
    var detail: String
    /// What Retry opens again.
    var source: MediaSource
    /// The card's buttons, left to right.
    var actions: [FailureActionView]
}

enum FailureKind: String, Codable, CaseIterable {
    case missingCodec = "missing_codec"
    case renderer, application
    case signInRequired = "sign_in_required"
}

enum FailureAction: String, Codable, CaseIterable {
    case retry
    case openAnother = "open_another"
    case copyDetails = "copy_details"
    case signInToYoutube = "sign_in_to_youtube"
}

/// One button of the failure card.
struct FailureActionView: Codable, Equatable {
    var action: FailureAction
    var label: String
}
