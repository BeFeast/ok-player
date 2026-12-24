import Foundation
import SwiftUI

/// What the About tab of Media Information shows for a YouTube, Facebook or
/// Instagram video (#1328, #1128): the whole title, the channel, the publication date, the counts,
/// the category and tags, and the full description. Comments stay on the site.
struct VideoAbout: Equatable {
    struct Fact: Equatable {
        let label: String
        let value: String
        let symbol: String
    }

    let title: String
    let channel: String?
    let channelPage: URL?
    let facts: [Fact]
    let categories: [String]
    let tags: [String]
    let description: String?
    /// The description as the core cut it, ready to draw.
    let parts: [MediaInfoSheet.DescriptionPart]

    init(title: String, page: MediaInfoSheet.VideoPage, parts: [MediaInfoSheet.DescriptionPart] = [], duration: String?,
         locale: Locale = .autoupdatingCurrent) {
        self.title = title
        channel = page.channel
        channelPage = page.channelUrl.flatMap(Self.webAddress)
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
        if parts.isEmpty, let text = page.description {
            self.parts = [MediaInfoSheet.DescriptionPart(text: text)]
        } else {
            self.parts = parts
        }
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

    /// The address a time code has inside the text. It never leaves the panel:
    /// only `attributed` writes it, and only for a part with `seconds`.
    private static let timeScheme = "okp-time"

    /// Draw the core's pieces. The text is never altered or read as markup.
    static func attributed(_ parts: [MediaInfoSheet.DescriptionPart]) -> AttributedString {
        parts.reduce(into: AttributedString()) { result, part in
            var run = AttributedString(part.text)
            if let url = part.url {
                run.link = webAddress(url)
            } else if let seconds = part.seconds {
                run.link = URL(string: "\(timeScheme):\(seconds)")
            }
            result += run
        }
    }

    /// `text` as an address the browser may be given: `http` or `https` only.
    static func webAddress(_ text: String) -> URL? {
        URL(string: text).flatMap { isWeb($0) ? $0 : nil }
    }

    static func isWeb(_ url: URL) -> Bool {
        ["http", "https"].contains(url.scheme?.lowercased() ?? "")
    }

    /// Where a click on a time code goes, or `nil` for any other link.
    static func seconds(from url: URL) -> Double? {
        guard url.scheme == timeScheme else { return nil }
        return Double(url.absoluteString.dropFirst(timeScheme.count + 1))
    }
}

struct VideoAboutView: View {
    let about: VideoAbout
    /// Take a clicked link: the panel seeks or opens the browser.
    let follow: (URL) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: about.title)
                    .font(.system(size: 17, weight: .semibold))
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityAddTraits(.isHeader)
                if let channel = about.channel {
                    Label {
                        Text(channelText(channel))
                    } icon: {
                        Image(systemName: "person.crop.circle")
                    }
                    .font(.callout.weight(.medium))
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
                    .help(about.channelPage?.absoluteString ?? "")
                    .accessibilityLabel("Channel: \(channel)")
                    .accessibilityAddTraits(about.channelPage == nil ? [] : .isLink)
                    .accessibilityAction {
                        if let page = about.channelPage { follow(page) }
                    }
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
            if !about.parts.isEmpty {
                Text(VideoAbout.attributed(about.parts))
                    .textSelection(.enabled)
                    .lineSpacing(2)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
            } else {
                Text("No description available.").foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .environment(\.openURL, OpenURLAction { url in
            follow(url)
            return .handled
        })
    }

    private func channelText(_ channel: String) -> AttributedString {
        var text = AttributedString(channel)
        text.link = about.channelPage
        return text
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
