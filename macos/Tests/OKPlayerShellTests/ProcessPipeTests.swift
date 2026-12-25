@testable import OKPlayerShell
import XCTest

final class ProcessPipeTests: XCTestCase {
    /// Another program starts between the pipe and its own child, as the core does it: it
    /// inherits every descriptor that is not closed on exec.
    func testAProgramStartedMeanwhileDoesNotHoldThePipe() throws {
        let input = Pipe.forProcess(), output = Pipe.forProcess()
        var other: pid_t = 0
        let arguments: [UnsafeMutablePointer<CChar>?] = [strdup("sleep"), strdup("20"), nil]
        defer { arguments.forEach { free($0) } }
        XCTAssertEqual(posix_spawn(&other, "/bin/sleep", nil, nil, arguments, nil), 0)
        defer {
            kill(other, SIGKILL)
            waitpid(other, nil, 0)
        }

        let cat = Process()
        cat.executableURL = URL(fileURLWithPath: "/bin/cat")
        cat.standardInput = input
        cat.standardOutput = output
        try cat.run()
        try input.fileHandleForWriting.write(contentsOf: Data("answer".utf8))
        try input.fileHandleForWriting.close()
        let ended = expectation(description: "the end of the input and of the output arrives")
        DispatchQueue.global().async {
            let answer = try? output.fileHandleForReading.readToEnd()
            XCTAssertEqual(answer, Data("answer".utf8))
            ended.fulfill()
        }
        wait(for: [ended], timeout: 5)
        if cat.isRunning { cat.terminate() }
    }

    func testTheAppMakesNoOtherPipes() throws {
        let sources = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../Sources").standardizedFileURL
        let files = try XCTUnwrap(FileManager.default.enumerator(at: sources, includingPropertiesForKeys: nil))
        var checked = 0
        for case let file as URL in files
        where file.pathExtension == "swift" && file.lastPathComponent != "ProcessPipe.swift" {
            checked += 1
            XCTAssertFalse(try String(contentsOf: file, encoding: .utf8).contains("Pipe()"), file.lastPathComponent)
        }
        XCTAssertGreaterThan(checked, 100)
    }
}
