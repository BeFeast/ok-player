import AppKit

/// A self-contained library for checking the catalogue without contacting a server.
@MainActor
enum CatalogueSamples {
    nonisolated static func previewCounts(_ sample: [JellyfinTitle]) -> [String: Int] {
        ["all": sample.count, "started": sample.filter { $0.position > 0 }.count,
         "unseen": sample.filter { $0.position == 0 && $0.played != true }.count,
         "favorites": sample.filter { $0.favorite == true }.count]
    }

    static var data: (resume: [JellyfinTitle], recent: [JellyfinTitle], movies: [JellyfinTitle],
                      posters: [String: NSImage], backdrops: [String: NSImage]) {
        var movies: [JellyfinTitle] = []
        var posters: [String: NSImage] = [:]
        var backdrops: [String: NSImage] = [:]
        func add(_ art: Cover, _ title: String, _ year: Int, _ minutes: Double, _ genres: [String],
                 _ story: String, progress: Double = 0) {
            let id = "sample-\(art.rawValue)"
            let duration = minutes * 60
            movies.append(JellyfinTitle(id: id, title: title, kind: "Movie", series: nil, overview: story,
                                        year: year, season: nil, episode: nil, duration: duration,
                                        position: progress * duration, progress: progress, artwork: true,
                                        genres: genres, played: art == .piano, favorite: art == .orbit,
                                        backdrop: art == .beacon))
            posters[id] = NSImage(size: NSSize(width: 340, height: 510), flipped: false) { bounds in
                art.draw(title, in: bounds)
                return true
            }
            if art == .beacon {
                backdrops[id] = NSImage(size: NSSize(width: 1024, height: 576), flipped: false) { bounds in
                    Cover.coast(in: bounds, light: 775)
                    return true
                }
            }
        }
        add(.beacon, "The Last Beacon", 2025, 118, ["Mystery", "Drama"],
            "On her final night at a remote lighthouse, a radio operator picks up a distress call from a ship that sank the year she was born.",
            progress: 0.38)
        add(.metro, "Night Local", 2023, 97, ["Thriller"],
            "The last train out of the city stops at a station erased from every map.", progress: 0.72)
        add(.sail, "Still Water", 2024, 105, ["Drama", "Adventure"],
            "Two estranged sisters have one summer to sail their father's boat home.", progress: 0.16)
        add(.orbit, "Slow Orbit", 2026, 131, ["Science Fiction"],
            "An engineer stranded above Saturn builds a telescope to look for her garden on Earth.")
        add(.road, "Cinder Pass", 2022, 112, ["Western", "Adventure"],
            "A retired guide returns to the valley when winter closes the only road out.")
        add(.piano, "Blue Notes", 2019, 89, ["Music", "Documentary"],
            "A piano tuner visits the last six jazz clubs still open on the riverfront.")
        add(.door, "Room 17", 2025, 87, ["Mystery"],
            "A hotel clerk begins to recognise the handwriting in a century-old guest book.")
        add(.echo, "After the Tone", 2021, 92, ["Romance", "Drama"],
            "A wrong number connects two insomniacs on opposite sides of the Atlantic.")
        add(.eclipse, "Double Take", 2024, 114, ["Crime", "Thriller"],
            "A street photographer finds her own face in a stranger's contact sheets.")
        add(.sun, "Sunday in June", 2020, 98, ["Comedy"],
            "Three generations gather for a wedding on the hottest day of the year.")
        return (movies.filter { $0.progress > 0 }, movies.filter { $0.progress == 0 }, movies, posters, backdrops)
    }
}

private enum Cover: String {
    case beacon, metro, sail, orbit, road, piano, door, echo, eclipse, sun

    private static func ink(_ rgb: Int) -> NSColor {
        NSColor(srgbRed: CGFloat(rgb >> 16) / 255, green: CGFloat(rgb >> 8 & 255) / 255,
                blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }

    private static func shape(_ rgb: Int, _ start: (CGFloat, CGFloat), _ points: (CGFloat, CGFloat)...) {
        let path = NSBezierPath()
        path.move(to: NSPoint(x: start.0, y: start.1))
        for (x, y) in points { path.line(to: NSPoint(x: x, y: y)) }
        path.close()
        ink(rgb).setFill()
        path.fill()
    }

    private static func disc(_ rgb: Int, _ x: CGFloat, _ y: CGFloat, _ radius: CGFloat) {
        ink(rgb).setFill()
        NSBezierPath(ovalIn: NSRect(x: x - radius, y: y - radius, width: 2 * radius, height: 2 * radius)).fill()
    }

    private static func block(_ rgb: Int, _ x: CGFloat, _ y: CGFloat, _ width: CGFloat, _ height: CGFloat) {
        ink(rgb).setFill()
        NSRect(x: x, y: y, width: width, height: height).fill()
    }

    static func coast(in bounds: NSRect, light x: CGFloat) {
        let w = bounds.width
        NSGradient(colors: [ink(0xffbd77), ink(0xdb6865), ink(0x583e6a), ink(0x172944)])?
            .draw(from: NSPoint(x: 0, y: 192), to: NSPoint(x: 0, y: bounds.height), options: [])
        disc(0xffda91, x - 69, 241, 87)
        shape(0x804664, (0, 200), (0, 340), (x * 0.32, 265), (x * 0.48, 274), (x - 85, 200))
        shape(0x493754, (0, 198), (0, 280), (x * 0.19, 249), (x * 0.28, 225), (x - 145, 198))
        NSGradient(starting: ink(0x091932), ending: ink(0x874765))?
            .draw(from: .zero, to: NSPoint(x: 0, y: 203), options: [])
        for i in 0..<36 {
            let d = CGFloat(i)
            block(i < 14 ? 0xffba7a : 0xce706b, x - 128 + 24 * sin(d * 4), 199 - 4 * d, 100 - d * 2, 2)
        }
        let rock = 0x101a32
        shape(rock, (x - 125, 150), (x - 61, 176), (x - 26, 234), (x + 38, 241),
              (x + 84, 260), (w, 310), (w, 0), (x - 247, 0), (x - 84, 97), (x - 40, 135))
        shape(rock, (x - 18, 225), (x - 9, 328), (x + 9, 328), (x + 18, 225))
        block(rock, x - 17, 323, 34, 5)
        block(rock, x - 10, 328, 20, 16)
        block(0xffeeb6, x - 7, 329, 14, 13)
        shape(rock, (x - 15, 343), (x, 357), (x + 15, 343))
        block(0xffce84, x - 5, 287, 4, 9)
        shape(0xffd695, (x - 9, 331), (x - 9, 340), (x - 180, 368))
    }

    func draw(_ title: String, in bounds: NSRect) {
        func lettering(_ y: CGFloat, _ rgb: Int, font: String = "AvenirNext-Bold", spacing: CGFloat = 1) {
            let text = title.uppercased() as NSString
            func attrs(_ size: CGFloat) -> [NSAttributedString.Key: Any] {
                [.font: NSFont(name: font, size: size) ?? NSFont.boldSystemFont(ofSize: size),
                 .kern: spacing, .foregroundColor: Self.ink(rgb)]
            }
            let tracking = CGFloat(text.length) * spacing
            let width = text.size(withAttributes: attrs(48)).width - tracking
            let style = attrs(min(64, 48 * (292 - tracking) / width))
            text.draw(at: NSPoint(x: (340 - text.size(withAttributes: style).width) / 2, y: y), withAttributes: style)
        }
        func sky(_ bottom: Int, _ top: Int) {
            NSGradient(starting: Self.ink(bottom), ending: Self.ink(top))?.draw(in: bounds, angle: 90)
        }
        let cream = 0xffefd3, navy = 0x101a32
        switch self {
        case .beacon:
            Self.coast(in: bounds, light: 228)
            lettering(407, cream, font: "Baskerville", spacing: 3)
        case .metro:
            sky(0xf42439, 0xff936c)
            Self.disc(cream, 156, 315, 102)
            for i in 0..<12 {
                let x = CGFloat(i * 30), h = CGFloat(150 + (i * 71) % 180)
                Self.block(navy, x, 0, 31, h)
                for j in 1...4 { Self.block(0xff7046, x + 7, h - CGFloat(16 * j), 10, 4) }
            }
            Self.shape(0xff3e3b, (0, 95), (340, 202), (340, 160), (0, 90))
            lettering(25, cream, font: "HelveticaNeue-CondensedBlack")
        case .sail:
            sky(0x01374c, 0x58bbb9)
            for i in 0..<15 {
                let y = CGFloat(i * 22)
                Self.shape(0x107686, (0, y), (340, y + 50), (340, y + 58))
            }
            Self.shape(cream, (164, 200), (164, 365), (93, 203))
            Self.shape(0xf29b60, (177, 200), (177, 335), (236, 209))
            Self.shape(navy, (88, 191), (241, 200), (201, 172), (119, 172))
            lettering(58, cream, font: "Baskerville", spacing: 4)
        case .orbit:
            sky(0x32154b, 0x0c102e)
            for i in 0..<62 { Self.disc(cream, CGFloat(i * 97 % 340), CGFloat(i * i * 29 % 510), 1) }
            Self.disc(0xef8a90, 170, 239, 103)
            Self.disc(0x55275e, 185, 227, 93)
            Self.shape(0xffca88, (0, 132), (340, 328), (340, 342), (0, 136))
            Self.disc(cream, 281, 355, 9)
            lettering(403, cream, spacing: 5)
        case .road:
            sky(0xf0ba58, 0xffe7b9)
            Self.disc(0xde4426, 170, 260, 82)
            Self.shape(0xae4731, (0, 54), (0, 341), (174, 192), (340, 253), (340, 0))
            Self.shape(0x522d38, (0, 0), (0, 250), (162, 156), (340, 317), (340, 0))
            Self.shape(0xffba70, (94, 0), (203, 133), (159, 164), (233, 134), (194, 0))
            lettering(398, 0x522d38, font: "HelveticaNeue-CondensedBlack")
        case .piano:
            sky(0x0d2a59, 0x215b8b)
            for i in 0..<8 {
                let x = CGFloat(i * 44), y = 230 + 75 * sin(CGFloat(i) * 0.9)
                Self.block(i == 3 ? 0xffb358 : cream, x, y, 40, 300)
                if i != 2 && i != 6 { Self.block(navy, x + 30, y + 80, 22, 275) }
            }
            lettering(44, 0xffb358, font: "Baskerville-Bold")
        case .door:
            sky(0x1f142c, 0xcc3744)
            Self.block(navy, 125, 171, 90, 173)
            Self.shape(cream, (191, 171), (205, 322), (205, 171), (342, 0), (238, 0))
            lettering(393, cream, spacing: 3)
        case .echo:
            sky(0x3c1d63, 0x121336)
            for i in 0..<34 {
                let x = CGFloat(i * 10), h = 17 + 73 * abs(sin(x / 38) * cos(x / 7))
                Self.block(i < 17 ? 0xff789b : 0xffc788, x, 263 - h, 5, h * 2)
            }
            lettering(53, cream, spacing: 2)
        case .eclipse:
            sky(0xdc402b, 0x9b1a2a)
            Self.disc(navy, 139, 285, 122)
            Self.disc(cream, 201, 200, 122)
            Self.disc(0xc32227, 201, 200, 62)
            Self.disc(navy, 201, 200, 24)
            lettering(427, cream, font: "HelveticaNeue-CondensedBlack")
        case .sun:
            sky(0xf59b73, 0xffe699)
            for i in 0..<12 {
                let a = CGFloat(i) * .pi / 6
                Self.disc(cream, 170 + 90 * cos(a), 284 + 90 * sin(a), 36)
            }
            Self.disc(0xe9583b, 170, 284, 73)
            lettering(57, 0x752635, font: "Baskerville-Bold")
        }
    }
}
