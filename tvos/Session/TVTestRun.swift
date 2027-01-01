import Foundation

/// A receipt for the installer, never an instruction to stop a process.
struct TVTestRun: Codable {
    let version: Int
    let run: UUID
    let pid: Int32
    let build: Int
    let launchedAt: Int

    static func record(in directory: URL, run: String?, build: String?) throws {
        let file = directory.appendingPathComponent("TestRun.json")
        if FileManager.default.fileExists(atPath: file.path) {
            try FileManager.default.removeItem(at: file)
        }
        guard let run, let id = UUID(uuidString: run), let build, let number = Int(build), number > 0 else { return }
        let receipt = TVTestRun(version: 1, run: id, pid: ProcessInfo.processInfo.processIdentifier,
                                build: number, launchedAt: Int(Date().timeIntervalSince1970))
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try JSONEncoder().encode(receipt).write(to: file, options: .atomic)
    }
}
