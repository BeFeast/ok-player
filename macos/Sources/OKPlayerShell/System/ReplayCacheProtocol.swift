import Foundation

// Wire documents for M28 Replay Cache
// (`rust/crates/okp-session/src/replay_cache.rs` and `rust/crates/okp-core/src/replay_cache.rs`).

enum ReplayCacheAction: Codable, Equatable {
    case setEnabled(enabled: Bool)
    case setLimit(maxBytes: UInt64)
    case cancelDownload
    case clear
    case saveSharedCopy(url: String)
    case deleteSharedCopy(url: String)
}

enum ReplayCacheStatusKind: String, Codable, CaseIterable, Equatable {
    case idle
    case disabled
    case `private`
    case toolUnavailable = "tool_unavailable"
    case downloading
    case ready
    case playingCached = "playing_cached"
    case error
}

enum ReplayCacheSourceState: String, Codable, CaseIterable, Equatable {
    case none
    case playingCached = "playing_cached"
    case cachedReady = "cached_ready"
    case caching
    case streamingMiss = "streaming_miss"
    case excludedPrivate = "excluded_private"
    case excludedDisabled = "excluded_disabled"
    case excludedIneligible = "excluded_ineligible"
}

struct ReplayCacheLimitOption: Codable, Equatable {
    var bytes: UInt64
    var label: String

    static let defaultOptions: [ReplayCacheLimitOption] = [
        ReplayCacheLimitOption(bytes: 1_073_741_824, label: "1 GiB"),
        ReplayCacheLimitOption(bytes: 2_147_483_648, label: "2 GiB"),
        ReplayCacheLimitOption(bytes: 5_368_709_120, label: "5 GiB"),
        ReplayCacheLimitOption(bytes: 10_737_418_240, label: "10 GiB"),
    ]
}

struct ReplayCacheView: Codable, Equatable {
    var enabled: Bool
    var privateSession: Bool
    var status: ReplayCacheStatusKind
    var statusLabel: String
    var downloading: Bool
    var downloadPercent: UInt8?
    var canCancel: Bool
    var canClear: Bool
    var entryCount: UInt64
    var pinnedCount: UInt64
    var usedBytes: UInt64
    var stagedBytes: UInt64
    var capacityBytes: UInt64
    var usageLabel: String
    var limitOptions: [ReplayCacheLimitOption]
    var activeSourceState: ReplayCacheSourceState
    var activeSourceLabel: String
    var lastNotice: String?
    var sharedCopyState: String?

    static let empty = ReplayCacheView(
        enabled: true,
        privateSession: false,
        status: .idle,
        statusLabel: "Ready for eligible public videos",
        downloading: false,
        downloadPercent: nil,
        canCancel: false,
        canClear: false,
        entryCount: 0,
        pinnedCount: 0,
        usedBytes: 0,
        stagedBytes: 0,
        capacityBytes: 5_368_709_120,
        usageLabel: "0 B of 5 GiB · 0 items",
        limitOptions: ReplayCacheLimitOption.defaultOptions,
        activeSourceState: .none,
        activeSourceLabel: "No online video active",
        lastNotice: nil
    )
}
