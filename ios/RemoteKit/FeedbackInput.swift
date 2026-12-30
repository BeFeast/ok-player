/// What a viewer can change in the form of a report. Compared with what the form opened with, it says
/// whether anything would be lost.
public struct FeedbackInput<Kind: Equatable, Picture: Equatable>: Equatable {
    public var text: String
    public var kind: Kind
    public var name: String
    public var picture: Picture?
    public var includesDiagnostics: Bool

    public init(text: String = "", kind: Kind, name: String = "", picture: Picture? = nil, includesDiagnostics: Bool = true) {
        self.text = text
        self.kind = kind
        self.name = name
        self.picture = picture
        self.includesDiagnostics = includesDiagnostics
    }
}

/// A chosen picture takes a while to load. Only the last choice counts, and none after a removal.
public struct PictureLoad: Equatable {
    private var last = 0
    public private(set) var isLoading = false

    public init() {}

    public mutating func begin() -> Int {
        last += 1
        isLoading = true
        return last
    }

    /// Whether this result is still wanted.
    public mutating func end(_ load: Int) -> Bool {
        guard load == last, isLoading else { return false }
        isLoading = false
        return true
    }

    public mutating func forget() { isLoading = false }
}
