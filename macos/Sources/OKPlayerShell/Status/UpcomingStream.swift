import Foundation

/// A premiere or a live stream on YouTube that has not begun. The session reports it as a
/// failed open, with the reason that yt-dlp gives. It is no failure for the viewer.
struct UpcomingStream: Equatable {
    let video: String
    let isPremiere: Bool

    init?(_ card: FailureCard) {
        let message = card.message.lowercased()
        isPremiere = message.contains("premieres in") || message.contains("premiere will begin")
        guard isPremiere || message.contains("live event will begin"),
              let video = Self.video(in: card.source.location) else { return nil }
        self.video = video
    }

    static func video(in location: String) -> String? {
        guard let url = URLComponents(string: location), let host = url.host?.lowercased() else { return nil }
        let parts = url.path.split(separator: "/").map(String.init)
        let id: String?
        if host == "youtu.be" {
            id = parts.first
        } else if host == "youtube.com" || host.hasSuffix(".youtube.com") {
            id = url.queryItems?.first { $0.name == "v" }?.value
                ?? (["live", "shorts", "embed"].contains(parts.first ?? "") ? parts.dropFirst().first : nil)
        } else {
            id = nil
        }
        guard let id, id.count == 11,
              id.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-" || $0 == "_") }) else { return nil }
        return id
    }

    var page: URL { URL(string: "https://www.youtube.com/watch?v=\(video)")! }
    var heading: String { isPremiere ? "This premiere hasn’t started yet" : "This live stream hasn’t started yet" }

    struct Details: Equatable {
        var title: String?
        var channel: String?
        var start: Date?
    }

    /// The lines under the heading. Without a date the page may still tell of it.
    func text(_ details: Details, now: Date = Date()) -> String {
        var lines = [details.title, details.channel].compactMap { $0 }
        if let start = details.start {
            let day = DateFormatter()
            day.locale = Locale(identifier: "en_\(Locale.current.region?.identifier ?? "US")")
            day.setLocalizedDateFormatFromTemplate("EEEE d MMMM jmm")
            lines.append("Starts \(day.string(from: start))")
            let left = Self.left(until: start, now: now)
            lines.append(left.map { "In \($0). It will play here by itself." } ?? "Starting any moment. It will play here by itself.")
        } else {
            lines.append("It will play here by itself when it starts.")
        }
        return lines.joined(separator: "\n")
    }

    static func left(until start: Date, now: Date) -> String? {
        let seconds = Int(start.timeIntervalSince(now).rounded(.up))
        guard seconds > 0 else { return nil }
        let (days, hours, minutes) = (seconds / 86400, seconds / 3600 % 24, seconds / 60 % 60)
        if days > 0 { return "\(days) d \(hours) h \(minutes) min" }
        if hours > 0 { return "\(hours) h \(minutes) min" }
        return String(format: "%d:%02d", minutes, seconds % 60)
    }

    /// The scheduled time of `video` in its page. The page has other videos too, and some of them wait
    /// for a start of their own.
    static func start(_ video: String, inPage page: String) -> Date? {
        guard let own = page.range(of: "\"liveStreamabilityRenderer\":{\"videoId\":\"\(video)\"") else { return nil }
        var about = page[own.upperBound...].prefix(8_000)
        if let next = about.range(of: "\"videoId\":\"") { about = about[..<next.lowerBound] }
        guard let found = about.range(of: #""scheduledStartTime":"\d{9,11}""#, options: .regularExpression),
              let seconds = TimeInterval(about[found].filter(\.isNumber)) else { return nil }
        return Date(timeIntervalSince1970: seconds)
    }

    /// The title and the channel in the page of the video. oEmbed has neither before the start.
    static func about(_ video: String, inPage page: String) -> (title: String?, channel: String?) {
        guard let found = page.range(of: "\"videoDetails\":{\"videoId\":\"\(video)\"") else { return (nil, nil) }
        let details = page[found.lowerBound...].prefix(40_000)
        func value(_ name: String) -> String? {
            guard let field = details.range(of: #""\#(name)":"(?:[^"\\]|\\.)*""#, options: .regularExpression) else { return nil }
            let text = details[field].dropFirst(name.count + 3)
            let read = try? JSONDecoder().decode(String.self, from: Data(text.utf8))
            return read.flatMap { $0.isEmpty ? nil : $0 }
        }
        return (value("title"), value("author"))
    }

    func details(_ session: URLSession) async -> Details {
        guard let page = await text(at: self.page, session) else { return Details() }
        let about = Self.about(video, inPage: page)
        return Details(title: about.title, channel: about.channel, start: Self.start(video, inPage: page))
    }

    private func text(at url: URL, _ session: URLSession) async -> String? {
        var request = URLRequest(url: url, timeoutInterval: 10)
        request.setValue("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15",
                         forHTTPHeaderField: "User-Agent")
        request.setValue("en", forHTTPHeaderField: "Accept-Language")
        request.setValue("SOCS=CAI", forHTTPHeaderField: "Cookie")
        guard let (data, response) = try? await session.data(for: request),
              (response as? HTTPURLResponse)?.statusCode == 200 else { return nil }
        return String(decoding: data, as: UTF8.self)
    }
}
