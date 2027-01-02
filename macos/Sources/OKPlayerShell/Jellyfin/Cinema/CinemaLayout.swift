import CoreGraphics

/// Where the screen, its caption and what rolls beside or under it stand. The screen is one object for
/// the whole Library: from page to page only its place changes.
struct CinemaLayout: Equatable {
    enum Page { case overview, library, title }
    /// The caption under the screen in columns, or beside it.
    enum Caption { case under, beside }

    let screen: CGRect
    let caption: CGRect
    let list: CGRect
    /// Where the details of the title roll, when they have a place of their own.
    let details: CGRect?
    let style: Caption
    let narrow: Bool
    /// The picture is upright or square, so the words stand beside it.
    var tall: Bool { details.map { $0.minY < screen.maxY } ?? false }

    static let inset: CGFloat = 24
    static let foldedHeight: CGFloat = 184

    /// `aspect` of the picture, `folded` while the viewer rolls through what is under the screen.
    init(size: CGSize, page: Page, aspect: CGFloat, folded: Bool) {
        let width = max(1, size.width), height = max(1, size.height)
        let narrow = width < 665
        let inset: CGFloat = narrow ? 14 : Self.inset
        let wide = aspect >= 1.3
        let inner = width - inset * 2
        self.narrow = narrow
        if page == .library && !narrow {
            let listWidth = max(330, min(470, (width * 0.38).rounded()))
            let x = listWidth + 20, area = width - listWidth - 20 - inset
            list = CGRect(x: 0, y: 0, width: listWidth, height: height)
            style = .beside
            if wide {
                let high = min(area / max(aspect, 1.6), height * 0.52)
                screen = CGRect(x: x, y: 4, width: area, height: high)
                caption = .zero
                details = CGRect(x: x, y: high + 4, width: area + inset, height: max(0, height - high - 4))
            } else {
                let high = min(height * 0.6, area * 0.46 / aspect)
                screen = CGRect(x: x, y: 4, width: high * aspect, height: high)
                caption = .zero
                details = CGRect(x: x + high * aspect + 20, y: 0, width: area - high * aspect - 20 + inset, height: height)
            }
            return
        }
        details = nil
        if folded || (page == .library && narrow) {
            let high: CGFloat = narrow ? 112 : Self.foldedHeight
            let across = min(high * aspect, high * 1.778)
            let gap: CGFloat = narrow ? 12 : 24
            screen = CGRect(x: inset, y: 4, width: across, height: high)
            caption = CGRect(x: inset + across + gap, y: 4, width: max(0, inner - across - gap), height: high)
            list = CGRect(x: 0, y: high + 16, width: width, height: max(0, height - high - 16))
            style = .beside
            return
        }
        let share: CGFloat = page == .title ? 0.6 : 0.53
        let high = narrow ? min(width * 0.5625, height * 0.42) : min(inner / 2.05, height * share)
        let across = wide ? (page == .title || narrow ? width : inner) : high * aspect
        let below: CGFloat = narrow ? 128 : 124
        screen = CGRect(x: (width - across) / 2, y: page == .title || narrow ? 0 : 4, width: across, height: high)
        caption = CGRect(x: inset, y: high + 16, width: inner, height: below)
        list = CGRect(x: 0, y: high + below + 20, width: width, height: max(0, height - high - below - 20))
        style = .under
    }
}
