import Foundation

extension Pipe {
    /// A pipe for the input or output of a `Process`.
    ///
    /// `Pipe()` leaves both ends open for every program that is started meanwhile, and the core
    /// starts yt-dlp and ffmpeg at any time. Such a program would hold the pipe until it ends,
    /// and whoever reads to the end of it would wait that long. The child still gets its end:
    /// `Process` gives it a copy.
    static func forProcess() -> Pipe {
        let pipe = Pipe()
        for end in [pipe.fileHandleForReading, pipe.fileHandleForWriting] {
            _ = fcntl(end.fileDescriptor, F_SETFD, FD_CLOEXEC)
        }
        return pipe
    }
}
