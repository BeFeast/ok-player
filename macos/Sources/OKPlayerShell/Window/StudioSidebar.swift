import SwiftUI

/// Home's wide light layout reuses the same collection routes and account
/// checks as the compact toolbar. It never fetches another copy of a library.
struct StudioSidebar: View {
    let chrome: BrowserChrome
    var azure = false

    static func width(for width: CGFloat) -> CGFloat? {
        guard width >= 900 else { return nil }
        return min(264, max(180, (width * 0.178).rounded()))
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 10) {
                    if let icon = BrandIcon.welcome ?? BrandIcon.application {
                        Image(nsImage: icon).resizable().scaledToFit()
                            .frame(width: 36, height: 36).accessibilityHidden(true)
                    } else {
                        Image(systemName: "play.circle.fill").font(.system(size: 30))
                            .foregroundStyle(Riviera.accent)
                    }
                    Text("OK Player").font(.system(size: 20, weight: .semibold)).tracking(-0.7)
                }
                .padding(.leading, 9).padding(.bottom, 22)
                destination(.home)
                ForEach(BrowserShortcut.allCases, id: \.self) { kind in
                    collection(kind)
                }
                destination(.history)
                Text("Collections")
                    .font(.system(size: 13, weight: .semibold)).foregroundStyle(Riviera.muted)
                    .padding(.leading, 12).padding(.top, 22).padding(.bottom, 2)
                destination(.playlists)
                destination(.local)
                if chrome.shortcutLibrary != nil { destination(.jellyfin) }
            }
            .font(.system(size: 15, weight: .medium))
            .foregroundStyle(Riviera.ink)
            .buttonStyle(.plain)
            .padding(.horizontal, 12).padding(.vertical, 24)
        }
        .scrollBounceBehavior(.basedOnSize)
        .background(WindowDragBackground())
        .background(sidebarGradient)
        .overlay(alignment: .trailing) {
            Rectangle().fill(azure ? Color(nsColor: .fromSRGB(0xB5D2EF)) : PaletteRole.borderSubtle.swiftUI)
                .frame(width: 1)
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Browse")
    }

    private var sidebarGradient: LinearGradient {
        LinearGradient(stops: [
            .init(color: Color(nsColor: .fromSRGB(azure ? 0xEDF7FF : 0xF0F8F9)), location: 0),
            .init(color: Color(nsColor: .fromSRGB(azure ? 0xD2E9FF : 0xD9EAE9)), location: azure ? 0.64 : 0.5),
            .init(color: Color(nsColor: .fromSRGB(azure ? 0xE5F2FF : 0xE5EEEF)), location: 1)
        ], startPoint: .topLeading, endPoint: .bottomTrailing)
    }

    private func row(_ title: String, symbol: String, active: Bool = false) -> some View {
        let normal = azure ? Color(nsColor: .fromSRGB(0x27496D)) : Riviera.ink
        let text = active ? PaletteRole.link.swiftUI : normal
        return HStack(spacing: 10) {
            Image(systemName: symbol).frame(width: 20)
                .foregroundStyle(azure && active ? Riviera.accent : text)
            Text(title).lineLimit(1).fontWeight(active ? .semibold : .medium)
        }
        .foregroundStyle(text)
        .padding(.horizontal, 12)
        .frame(maxWidth: .infinity, minHeight: 39, alignment: .leading)
        .background(.white.opacity(active ? (azure ? 1 : 0.84) : 0), in: RoundedRectangle(cornerRadius: 10))
        .contentShape(Rectangle())
    }

    private func destination(_ item: BrowserDestination) -> some View {
        let active = item == .home
        return HistoryButton("sidebar." + item.rawValue, action: {
            if item == .jellyfin { chrome.openLibraries() }
            else { chrome.navigate(to: item) }
        }) {
            row(item.rawValue, symbol: active ? "house.fill" : item.symbol, active: active)
        }
        .accessibilityAddTraits(active ? .isSelected : [])
    }

    @ViewBuilder private func collection(_ kind: BrowserShortcut) -> some View {
        let roots = chrome.shortcutRoots(kind)
        let label = kind.rawValue.capitalized
        if roots.count == 1, let root = roots.first {
            HistoryButton("sidebar." + kind.rawValue, action: { chrome.openLibrary(root) }) {
                row(label, symbol: kind.symbol)
            }.help(root.title)
        } else if roots.count > 1 {
            Menu {
                ForEach(roots) { root in Button(root.title) { chrome.openLibrary(root) } }
            } label: {
                row(label, symbol: kind.symbol)
            }
            .menuStyle(.button)
            .menuIndicator(.hidden)
            .buttonStyle(.plain)
            .overlay(alignment: .trailing) {
                Image(systemName: "chevron.down").font(.caption).padding(.trailing, 12)
                    .allowsHitTesting(false).accessibilityHidden(true)
            }
            .accessibilityLabel(label + " libraries")
        }
    }
}
