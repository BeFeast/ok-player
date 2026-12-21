import AppKit

/// The file location shown in On This Mac details (#1192). Only a local
/// source has one: a link or a server title never reaches this text.
enum LocalFilePath {
    /// The absolute file path for a local source, or nil for anything else.
    static func display(_ source: MediaSource) -> String? {
        guard source.kind == .local else { return nil }
        let path = source.location.trimmingCharacters(in: .whitespacesAndNewlines)
        guard path.hasPrefix("/") else { return nil }
        return path
    }

    /// Put the path on the pasteboard as text and as a file URL, so it pastes
    /// as a path into a text field and as the file into Finder or a terminal.
    @discardableResult
    static func copy(_ source: MediaSource, to pasteboard: NSPasteboard = .general) -> Bool {
        guard let path = display(source) else { return false }
        pasteboard.clearContents()
        pasteboard.declareTypes([.string, .fileURL], owner: nil)
        pasteboard.setString(path, forType: .string)
        pasteboard.setString(URL(fileURLWithPath: path).absoluteString, forType: .fileURL)
        return true
    }
}
