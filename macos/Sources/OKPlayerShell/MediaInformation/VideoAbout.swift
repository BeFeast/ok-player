import Foundation
import SwiftUI

/// What the About tab of Media Information shows for a YouTube watch page
/// (#1328): the whole title, the channel, the publication date, the counts,
/// the category and tags, and the full description. Comments stay on YouTube.
struct VideoAbout: Equatable {
    struct Fact: Equatable {
        let label: String
        let value: String
        let symbol: String
    }

    let title: String
    let channel: String?
    let facts: [Fact]
    let categories: [String]
    let tags: [String]
    let description: String?

    init(title: String, page: MediaInfoSheet.YouTube, duration: String?,
         locale: Locale = .autoupdatingCurrent) {
        self.title = title
        channel = page.channel
        var facts: [Fact] = []
        if let published = page.published.flatMap({ Self.publishedDate($0, locale: locale) }) {
            facts.append(.init(label: "Published", value: published, symbol: "calendar"))
        }
        if let views = page.viewCount {
            facts.append(.init(label: "Views", value: views.formatted(.number.locale(locale)), symbol: "eye"))
        }
        if let likes = page.likeCount {
            facts.append(.init(label: "Likes", value: likes.formatted(.number.locale(locale)), symbol: "hand.thumbsup"))
        }
        if let duration, !duration.isEmpty {
            facts.append(.init(label: "Duration", value: duration, symbol: "clock"))
        }
        self.facts = facts
        categories = page.categories ?? []
        tags = page.tags ?? []
        description = page.description
    }

    /// The session sends a calendar date (`YYYY-MM-DD`) with no time of day:
    /// show that same day in the reader's language, whatever their time zone.
    static func publishedDate(_ text: String, locale: Locale) -> String? {
        let parts = text.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3, text.count == 10 else { return nil }
        var calendar = Calendar(identifier: .gregorian)
        guard let utc = TimeZone(identifier: "UTC") else { return nil }
        calendar.timeZone = utc
        let components = DateComponents(year: parts[0], month: parts[1], day: parts[2])
        guard components.isValidDate(in: calendar), let date = calendar.date(from: components) else { return nil }
        return date.formatted(Date.FormatStyle(date: .long, time: .omitted, locale: locale,
                                               calendar: calendar, timeZone: utc))
    }

    /// The description with each web address it contains made followable.
    /// Only `http` and `https` links become links; the text is never altered.
    static func linked(_ text: String) -> AttributedString {
        guard let detector = try? NSDataDetector(types: NSTextCheckingResult.CheckingType.link.rawValue) else {
            return AttributedString(text)
        }
        var result = AttributedString()
        var cursor = text.startIndex
        for match in detector.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
            guard let url = match.url, ["http", "https"].contains(url.scheme?.lowercased() ?? ""),
                  let range = Range(match.range, in: text), range.lowerBound >= cursor else { continue }
            result += AttributedString(text[cursor..<range.lowerBound])
            var link = AttributedString(text[range])
            link.link = url
            result += link
            cursor = range.upperBound
        }
        result += AttributedString(text[cursor...])
        return result
    }
}

struct VideoAboutView: View {
    let about: VideoAbout

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: about.title)
                    .font(.system(size: 17, weight: .semibold))
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityAddTraits(.isHeader)
                if let channel = about.channel {
                    Label(channel, systemImage: "person.crop.circle")
                        .font(.callout.weight(.medium))
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                        .accessibilityLabel("Channel: \(channel)")
                }
            }
            if !about.facts.isEmpty {
                facts
            }
            if !about.categories.isEmpty {
                labels("Category", symbol: "square.grid.2x2", items: about.categories)
            }
            if !about.tags.isEmpty {
                labels("Tags", symbol: "number", items: about.tags)
            }
            Divider()
            Label("Description", systemImage: "text.alignleft")
                .font(.system(size: 15, weight: .semibold))
                .accessibilityAddTraits(.isHeader)
            if let description = about.description {
                Text(VideoAbout.linked(description))
                    .textSelection(.enabled)
                    .lineSpacing(2)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .environment(\.openURL, OpenURLAction { url in
                        ["http", "https"].contains(url.scheme?.lowercased() ?? "") ? .systemAction : .discarded
                    })
            } else {
                Text("No description available.").foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var facts: some View {
        HStack(alignment: .top, spacing: 12) {
            ForEach(Array(about.facts.enumerated()), id: \.offset) { index, fact in
                if index > 0 { Divider() }
                VStack(alignment: .leading, spacing: 5) {
                    Label(fact.label, systemImage: fact.symbol)
                        .font(.caption.weight(.medium)).foregroundStyle(.secondary)
                    Text(fact.value)
                        .font(.system(size: 17, weight: .semibold, design: .rounded))
                        .monospacedDigit()
                        .minimumScaleFactor(0.7)
                        .lineLimit(1)
                        .textSelection(.enabled)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityElement(children: .combine)
            }
        }
        .padding(14)
        .background(LinearGradient(colors: [Color.accentColor.opacity(0.14), Color.accentColor.opacity(0.055)],
                                   startPoint: .topLeading, endPoint: .bottomTrailing),
                    in: RoundedRectangle(cornerRadius: 15))
    }

    private func labels(_ title: String, symbol: String, items: [String]) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            Label(title, systemImage: symbol)
                .font(.caption.weight(.medium)).foregroundStyle(.secondary)
            ChipFlow(spacing: 6) {
                ForEach(Array(items.enumerated()), id: \.offset) { _, item in
                    Text(verbatim: item)
                        .font(.callout)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 3)
                        .background(Color.secondary.opacity(0.13), in: Capsule())
                }
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(title): \(items.joined(separator: ", "))")
    }
}

/// Lay chips out in lines that wrap at the available width.
struct ChipFlow: Layout {
    var spacing: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let rows = arrange(subviews, width: proposal.width ?? .infinity)
        return CGSize(width: rows.width, height: rows.height)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let rows = arrange(subviews, width: bounds.width)
        for (index, origin) in rows.origins.enumerated() {
            subviews[index].place(at: CGPoint(x: bounds.minX + origin.x, y: bounds.minY + origin.y),
                                  proposal: ProposedViewSize(width: bounds.width, height: nil))
        }
    }

    private func arrange(_ subviews: Subviews, width: CGFloat) -> (origins: [CGPoint], width: CGFloat, height: CGFloat) {
        var origins: [CGPoint] = []
        var x: CGFloat = 0, y: CGFloat = 0, line: CGFloat = 0, widest: CGFloat = 0
        for subview in subviews {
            // A chip wider than the line wraps its own text instead of overflowing.
            let size = subview.sizeThatFits(ProposedViewSize(width: width.isFinite ? width : nil, height: nil))
            if x > 0 && x + size.width > width {
                x = 0
                y += line + spacing
                line = 0
            }
            origins.append(CGPoint(x: x, y: y))
            x += size.width + spacing
            line = max(line, size.height)
            widest = max(widest, x - spacing)
        }
        return (origins, widest, y + line)
    }
}
